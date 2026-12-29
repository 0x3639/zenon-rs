# `zenon-rs` v2 Architecture Upgrade Specification & Implementation Plan

- **Baseline Reference:** `github.com/zenon-network/go-zenon` (`dev`, commit `175f30560fa7347880f0c98cabb1ad27ba849f06`, `go1.27.1` / module `go 1.26.0`), `go-zenon-v1` (`main`, commit `124b4ced598e39431c4238c963b331a33f3d1d06`), & `zenon-rs` v1 (`main`, commit `b2ffbd0`, Rust `1.90` MSRV / host `rustc 1.100.1`, 14 validator crates, frozen `scripts/loc_audit.py` + `rustfmt.toml` baseline: **`85,035` non-test validator code LOC** / `103,532` prod raw / `111,409` test LOC / `7,146` examples / `222,087` total validator LOC; dev-only `zenon-testkit` excluded separately)
- **Reference Benchmark Host (`docs/BASELINE_MANIFEST.md`):** Apple M5 Max (`18` cores: `6P + 12E`), `48 GiB` RAM, `macOS 26.5.1 (25F80)`, `rustc 1.100.1`, `go1.27.1 darwin/arm64`
- **Architectural Target:** `zenon-rs` v2 — First-Principles Systems Re-Architecture Incorporating All `go-zenon-v1` Innovations + Purpose-Built Pure-Rust Storage (`zenon-store`: `HeightLog` + `AtomicSnapFile` + `redb 5.0` CoW B+Tree + Double-Buffered Stage-5 Flusher) + Wire-Exact Hand-Rolled Post-`Libp2pSpork` P2P + Ruthless 3rd-Party Dependency Purge (**`53 -> 15` direct workspace dependencies**; **`459 -> 73` external crates in `Cargo.lock` as built (`0` duplicates, `-84%`; Phase 8 budget `<= 75`)**)
- **Accepted ADR Baseline (`§2`):** **`D1 = S-B` (`redb 5.0.1` + Phase 1 Tip-Scale Exit Gate)**, **`D2 = P2P-A` (Hand-Rolled `Noise XX + Yamux + Kad + /znn/eth/1`, keeping `rust-libp2p` until Phase 8 3-way interop)**, **`D3 = C-A` (`11` RustCrypto/CSPRNG Crates)**, **`D4 = E-A` (Commit 0 + Bottom-Up Phases 0–8)** — **ALL ACCEPTED (Fable 5.2 xHigh AGREED with C1–C6)**
- **Consensus & Wire Contract:** **100% Byte-for-Byte Consensus, Wire (RLP / Protobuf / JSON-RPC), Crypto, Spork, and Formal Bend 2.0.40 Parity** (`0` consensus divergences from `go-zenon/dev` and `go-zenon-v1`)
- **Commit-0 Committed Ledgers:** [`docs/NUMERIC_BOUNDS.md`](NUMERIC_BOUNDS.md), [`docs/DEAL_WITH_ERR_LEDGER.md`](DEAL_WITH_ERR_LEDGER.md), [`docs/BUG_CATALOG.md`](BUG_CATALOG.md), [`docs/TEST_MIGRATION_LEDGER.md`](TEST_MIGRATION_LEDGER.md), [`docs/BASELINE_MANIFEST.md`](BASELINE_MANIFEST.md)

---

## Table of Contents

1. [Executive Summary & Architectural Diagnosis](#1-executive-summary--architectural-diagnosis)
2. [Architectural Decision Record (Accepted D1–D4 Baseline)](#2-architectural-decision-record-accepted-d1d4-baseline)
3. [Pillar 1 — Hand-Rolled Primitives & 3rd-Party Dependency Purge (`53 -> 15` Direct Deps)](#3-pillar-1--hand-rolled-primitives--3rd-party-dependency-purge-53---15-direct-deps)
4. [Pillar 2 — First-Principles Storage Architecture (`zenon-store`, `FlatOverlay`, `HotStateCache`, `BatchCommitter` & Stage-5 Flusher)](#4-pillar-2--first-principles-storage-architecture-zenon-store-flatoverlay-hotstatecache-batchcommitter--stage-5-flusher)
5. [Pillar 3 — Refined Acyclic Crate DAG (`L-1`–`L9.5`), 3-Way `ExecError` & Zero-Alloc Core/VM](#5-pillar-3--refined-acyclic-crate-dag-l-1l95-3-way-execerror--zero-alloc-corevm)
6. [Pillar 4 — Multi-Core Sync Pipeline (Stages 1–5 + 4b), O(1) Materialized Indexes & Consensus Boundaries](#6-pillar-4--multi-core-sync-pipeline-stages-15--4b-o1-materialized-indexes--consensus-boundaries)
7. [Pillar 5 — Concurrency Rank Collapse (`L0`–`L7`), P2P, Pillar, Hardened RPC & Deterministic `MockNode`](#7-pillar-5--concurrency-rank-collapse-l0l7-p2p-pillar-hardened-rpc--deterministic-mocknode)
8. [Non-Negotiable Consensus Parity Invariants, Ledgers & 11-Suite Formal Verification Upgrade](#8-non-negotiable-consensus-parity-invariants-ledgers--11-suite-formal-verification-upgrade)
9. [Phased Implementation Roadmap (Commit 0 + Phases 0–8)](#9-phased-implementation-roadmap-commit-0--phases-08)

---

## 1. Executive Summary & Architectural Diagnosis

### 1.1 Live Alphanet Baseline & Falsifiable 3-Tier Performance Targets

`zenon-rs` v1 (`b2ffbd0`) successfully completed Phase 1 of the **Bun-in-Rust** methodology: a 1:1 behavioral port of all 56 Go packages in `go-zenon/dev` into 14 acyclic Rust crates with zero consensus divergences, validated against 13 golden-vector suites (`25,343` lines), 4 Bend 2.0.40 formal proof suites (`160` laws, `101` mutants, `21` fault hooks), and a 6-node mixed Go+Rust adversarial testnet fuzzer.

However, live Alphanet Genesis-to-Tip observations (18-core Apple Silicon, identical peer set) demonstrated that **translating Go line-for-line into Rust only achieved a `~1.56x–2.0x` speedup over legacy `go-zenon`**, whereas redesigning execution, storage, caching, indexing, and pipelined sync (`go-zenon-v1`) achieved **`~4.5x` over `zenon-rs` v1 (`~7x–10x` over `go-zenon`)** even in garbage-collected Go:

| Client Implementation | Language & Storage Engine | Historical Live Reference Window | Sustained Sync Rate | Effective Latency / Momentum | Consensus Diffs |
|---|---|---|---|---:|---:|
| **`go-zenon`** (`dev` `175f3056`) | Go 1.26 / `syndtr/goleveldb` | `2,096,937` | `~540–600 mom/s` (L0 stalls) | `~1,760 µs` | `0` |
| **`zenon-rs` v1** (`b2ffbd0`) | Rust 1.90 / 5x `fjall 3.1.13` | `3,276,636` | `~1,110–1,230 mom/s` | `~820 µs` | `0` |
| **`go-zenon-v1`** (`124b4ced`) | Go 1.26 / `cockroachdb/pebble/v2` | `14,769,798` (live tip) | `~5,800 mom/s` (populated) | `~172 µs` | `0` |

#### Falsifiable 3-Tier Performance Gate Contract (`B7 + C3`, Anchored to `docs/BASELINE_MANIFEST.md`)

Rather than unanchored marketing ranges, `zenon-rs` v2 is gated on reproducible pre-Phase-0 baselines captured on the exact reference host (**Apple M5 Max, 18 cores [6P + 12E], 48 GiB RAM, macOS 26.5.1, `rustc 1.100.1`, `go1.27.1`**) in [`docs/BASELINE_MANIFEST.md`](BASELINE_MANIFEST.md), with explicit **Pass-Line Floors** (hard release gates) and **Stretch Targets**:

| Tier | Workload & Determinism Scope | Exact Measured Baseline (`docs/BASELINE_MANIFEST.md`) | **Pass-Line Floor (Release Gate)** | **Stretch Target** |
|---|---|---|---|---|
| **Tier 1** | **Per-Primitive Micro-Benchmarks** (`--release`, ns/op) | Go `175f3056` vs v1 `b2ffbd0`:<br>• `BigInt` 256 Add: `24.50` vs `18.43 ns`; 512/256 Div: `130.40` vs `186.92 ns`; Go DP: `140.40 ns` (`11 allocs`) vs v1 `52.52 ns`<br>• `PatchHashOnly14KB`: `12.15` vs `14.10 µs` (v1 lacked `sha3/asm`)<br>• `Proto` `AccountBlock` enc/dec: `465/698` vs `543/744 ns`<br>• `Ed25519` cofactorless `verify` cold vs cached key: `23.17 µs` (Go) vs **`18.06 µs` / `16.12 µs`** (v1, **`+10.7%` cached gain**)<br>• `GetAllDefinedSporks` (`h=30k`): `8,447` vs `1,975 ns`<br>• `GetMomentumBeforeTime` (`h=30k`): `2.04 ms` vs `1.31 ms` | **Hardware-bound crypto:** Cofactorless RFC 8032 `VerifyingKey::verify` (NEVER `verify_strict`!): cold `<= 18.5 µs`, cached `<= 16.5 µs` (**per-thread raw-32B `VerifyingKey` LRU w/ negative entries RETAINED per B6** after `10.7% > 5%` unbiased gain!); `PatchHashOnly14KB <= 10.0 µs` (`>= 1.4x` v1 via `sha3/asm`).<br>**Alloc/math/index/codec ops:** `U256` Add `<= 2.0 ns`, 512/256 Div `<= 30.0 ns`, DP `<= 15.0 ns`, `Proto` `AccountBlock` `<= 90/130 ns`, `SporkIndex <= 15 ns` (`>= 131x` v1), `TimestampIndex <= 50 ns` (`>= 26,126x` v1); full 37-row table in `BASELINE_MANIFEST.md`. | `PatchHashOnly14KB <= 5.0 µs`; `U256` Add `<= 1.0 ns`; `SporkIndex <= 5 ns`; `TimestampIndex <= 20 ns`; `0` heap allocs on all Tier-1 hot primitives. |
| **Tier 2a** | **Alphanet-Distribution Offline Replay** (`alphanet_archive.bin`, `2..=30,000`: `29,999` moms / `16,278` blks, `0` P2P variance) | **Full `2..=30k`:** Go **`400.4 mom/s`** (`2,497.7 µs/mom`) vs v1 **`728.7 mom/s`** (`1,372.3 µs/mom`, `1.82x` Go)<br>• Sparse `2..=10,001` (`10,000` moms): Go `1,702.4` vs v1 `3,105.9 mom/s`<br>• Populated `10,002..=30,000` (`19,999` moms): Go `289.6` vs v1 `527.0 mom/s` | **Full `2..=30k`:** **`>= 15,000 mom/s`** (`<= 66.7 µs/mom`; `>= 20.6x` v1, `>= 37.5x` Go) **AND** `>= 2.0x` `go-zenon-v1` on `alphanet_archive.bin`, `0` diffs.<br>• Sparse `2..=10,001`: `>= 30,000 mom/s`; Populated `10,002..=30,000`: `>= 10,000 mom/s`. | **Full `2..=30k`:** **`>= 50,000 mom/s`** (`<= 20.0 µs/mom`, `>= 124.9x` Go); Sparse `>= 80,000 mom/s`; Populated `>= 35,000 mom/s`. |
| **Tier 2b** | **Dense 10-Block/Momentum Offline Replay** (`dense_stress_archive.bin`, `2..=1,001`: `1,000` moms / `10,019` blks, `10.02` blk/mom, `0` P2P variance) | Go **`250.9 mom/s`** (`3,986.4 µs/mom`, `2,514 blk/s`) vs v1 **`712.6 mom/s`** (`1,403.3 µs/mom`, `7,140 blk/s`, `2.84x` Go) | **`>= 8,000 mom/s`** (`<= 125.0 µs/mom`, `>= 80,000 blk/s`; `>= 11.2x` v1, `>= 31.9x` Go), `0` diffs. | **`>= 25,000 mom/s`** (`<= 40.0 µs/mom`, `>= 250,000 blk/s`; `>= 99.6x` Go — Stage-4 serial VM + Ed25519 Amdahl ceiling). |
| **Tier 3** | **Multi-Node Network Sync** (local deterministic peer-set gate + public Alphanet reported) | Local `2`-seed loopback peer-set serving `alphanet_archive.bin` + live public Alphanet historical reference (`go-zenon` `~540–600`, v1 `~1,110–1,230`, `go-zenon-v1` `~5,800 mom/s`) | **Local peer-set gate:** **`>= 10,000 mom/s`** (`<= 100 µs/mom`) sustained over full archive, `0` diffs / `0` false quarantines / `0` stalls.<br>**Public Alphanet:** reported (`0` diffs; non-gating due to WAN/peer variance; target `>= 6,000 mom/s`, `< 35–40 min`). | Local peer-set **`>= 25,000 mom/s`**; Public Alphanet **`>= 10,000 mom/s`** (`< 25 min`). |

#### Per-Momentum Pipeline Latency Budget (Dense 10-Block Stress Momentum, ~180 KV Ops)

| Execution Stage | `go-zenon/dev` | `zenon-rs` v1 (`b2ffbd0`) | `zenon-rs` v2 Architecture Mechanism |
|---|---:|---:|---|
| **Stage 2: Decode + `ComputeHash` + PoW + ~9–11 Ed25519 Sigs** | `620 µs` | `375 µs` | Dedicated `NumCPU` OS pool, `[u8; 306]`/`[u8; 176]` stack hash w/ `sha3/asm`, `u128` PoW, parallel cofactorless RFC 8032 `ed25519-dalek` `VerifyingKey::verify` (**NO `"batch"`, NEVER `verify_strict`**) + **per-thread raw-32B `VerifyingKey` LRU w/ negative entries** (RETAINED per B6: `18.06 -> 16.12 µs`, `+10.7%`, scaling across `14+` Stage-2 cores to `~10.4 µs/mom`!) |
| **Stage 3: State Reads (`AccountStore`, `Mailbox`, `Spork`, `Cache`)** | `520 µs` | `140 µs` | 8-thread MVCC prefetcher warming 256-shard `HotStateCache` (version-matched to `commit_tx_id`) + O(1) `SporkIndex`/`TimestampIndex`/`DelegationIndex` |
| **Stage 4 + 4b: Serial VM Execution + Off-Thread `ChangesHash`** | `210 µs` | `110 µs` | Stack `Uint<N>`/`Int<N>` (`U256`/`U512`/`U768`/`I512`), lock-free `FlatOverlay` arena, `[u8; 128]` stack keys, **Stage 4b** off-thread streaming `ChangesHash` verification (ordered verdicts) |
| **Stage 5: Double-Buffered Async Flush (`HeightLog` + `redb`)** | `410 µs` | `195 µs` | Single FIFO flusher thread (`B_frozen` in flight alongside `B_staging`), `0`-miss in-RAM `rb_patch`, coalesced `HeightLog` + single-DB CoW `fdatasync` off Stage 4's critical path |
| **Measured Dense 10-Block Baseline -> v2 Target** | **`3,986 µs` (`250.9 mom/s`)** | **`1,403 µs` (`712.6 mom/s`)** | **`<= 125.0 µs` pass-line (`>= 8,000 mom/s`) / `<= 40.0 µs` stretch (`>= 25,000 mom/s`)** |

---

### 1.2 Why `zenon-rs` v1 Hit a Structural Ceiling

#### Quantitative Baseline of `zenon-rs` v1 (`b2ffbd0`)

| Workspace Metric | Current `zenon-rs` v1 Value | Root Architectural Issue |
|---|---:|---|
| **Frozen Validator Rust LOC (`scripts/loc_audit.py` + `rustfmt.toml`)** | **`85,035` non-test validator code LOC** (`103,532` prod raw [`8,277` comments, `10,220` blanks]; **`111,409` test LOC** [`36,321` inline + `46,665` mod + `28,423` integration]; `7,146` examples; **`222,087` total validator LOC**; dev-only `zenon-testkit` excluded separately: `1,170` prod code / `1,763` total) | Bloated by Go-idiom shims: 7,135-LOC custom RPC/HTTP server over `axum`, 2,400-LOC Go flag/JSON emulators, `2,280` prod LOC (+ `1,878` inline tests) `SwarmShared` glue in `zenon-p2p/src/libp2p/server.rs`, duplicated `ProtoRw`. *(Note: `-50%` code-only LOC is a reported target that NEVER justifies dropping a test, Bend proof, or check.)* |
| **Direct External `[workspace.dependencies]`** | **`53`** (`67` total entries incl. `14` internal workspace crates; `4` external 100% dead/unused) | Hybrid duplication: hand-rolled codecs, Argon2id, CLI flags, NAT, and log formatting *without* removing superseded crates |
| **Total Packages in `Cargo.lock`** | **`474`** (`15` workspace incl. `0`-dep `zenon-testkit` + **`459` external**, `421` unique external names, `33` duplicate crate names / `+38` extra instances up to 4x `hashbrown`) | `libp2p` (`349` crates = 76%), `reqwest`/`axum`/`tokio-tungstenite`/`tower*`/`url` (`~185` crates), `fjall` (`66` crates) |
| **Concurrent LSM Engines per `znnd` Process** | **`5` separate `FjallDb` instances** | `nom`, `cache`, `consensus`, `nodeDB` (`<5 MiB`), `peerDB` (`<500 KiB`) — ~10 compaction threads, `448 MiB` fragmented caches |
| **Dynamic Trait-Object Dispatches (L0–L5 `src/` only)** | **`317` `Arc<dyn ...>` + `18` `Box<dyn ...>`** | 3-to-5-layer `EnableDeleteDb -> MergedDb -> SkipDeletedDb -> SubDb -> FjallRoRaw` decorator stacks per KV lookup |
| **Panic-as-Control-Flow Call Sites (`docs/DEAL_WITH_ERR_LEDGER.md`)** | **`281` Rust v1 `deal_with_err` sites** (mapped to **`252` core + `41` outer = `293` Go `DealWithErr` sites**) + **`12` `catch_unwind`** | Mechanical port of Go's `common.DealWithErr` + `Supervisor` `defer RecoverStack()` (`Backtrace::force_capture()` on unwind) |
| **Synchronous Lock Nesting Depth** | **6 levels under `chain.insert`** (`21` `parking_lot` locks in L0–L5) | Mutex-gated snapshot reads (`LdbManager::changes`), re-entrant `MomentumPool -> EventHub -> AccountPool -> ChainCache` callbacks |

#### Tier-1 Fixes vs. Preserved Tier-2 Bottlenecks

`zenon-rs` v1 eliminated **Tier-1** language/wrapper overhead (replacing `goleveldb` with `fjall 3.1.13`, fixing `MergedDb::get` calling `has()` before `get()` which previously wasted 79% of `EnableDeleteDb::get` CPU, and buffering log output). However, because v1 was a mechanical 1:1 port, it preserved **all seven Tier-2 structural bottlenecks** from legacy `go-zenon` plus critical durability and dependency defects:

1. **Per-Momentum Unfsynced LSM Commits (~45M+ DB transactions to tip + `SIGKILL` Corruption Hazard):** `LdbManager::add` (`crates/zenon-common/src/db/versioned_db.rs:883-942`) and `CacheDbManager::add` (`crates/zenon-chain/src/cache/storage/db.rs:226-266`) allocate a throwaway `new_mem_db()` per momentum to serialize frontier keys, run `rollback_patch(&*prev_db, &patch)` issuing cold disk point-lookups for every mutated key (guaranteed misses on newly inserted `0x01`/`0x02`/`0x05`/`0x09` keys), re-read `get_frontier_identifier` from disk, and issue 3 separate unfsynced `PersistMode::Buffer` writes per momentum (`768` commits per 256 momentums) — risking lost momentums and cross-DB (`nom` vs `cache` vs `consensus`) desynchronization on `SIGKILL` or power loss.
2. **Single-Threaded Blocking Sync Loop:** `Downloader` (`crates/zenon-protocol/src/downloader/mod.rs:1328-1380`) and `ChainBridgeImpl` (`crates/zenon-protocol/src/chain_bridge.rs:760-950`) fetch from one peer at a time, poll completion via `10ms`/`100ms` sleep loops (`sync.rs:441-448`), and serialize RLP/Proto decode, `compute_hash`, 11+ Ed25519 verifications, PoW, VM execution, `ChainCache`, and DB writes on a single `tokio::task::spawn_blocking` thread holding `InsertGuard` (and literally `sleep_until` for up to `30s` inside the import worker on `ImportDeferredError`).
3. **5-Deep `Arc<dyn Db>` Virtual Dispatch, `RwLock<BTreeMap>` Clones & Immortal `0x55` Tombstones:** Every state read traverses `EnableDeleteDb -> MergedDb -> SkipDeletedDb -> SubDb -> FjallRoRaw`, heap-allocating `join_bytes` prefix `Vec<u8>`s and copying `data[1..].to_vec()` at every hop. Worse, `LdbManager` passes `full_delete = false` (`versioned_db.rs:920`), writing 0-byte `[]` tombstones into `0x55` so cancelled fusions, unlocked HTLCs/PTLCs, claimed rewards, and popped `[0x05]` pending mailbox entries **never compact out of the live frontier**.
4. **Zero Cross-Momentum Hot Cache & Mutex-Serialized Readers:** Even though MVCC snapshots are immutable, `MomentumPoolImpl::get_frontier_momentum_store`, `ChainCacheImpl::get_cache_store`, and `LdbManager::get` acquire `parking_lot::Mutex` guards (with historical `LdbManager::get` holding `self.changes.lock()` across multi-height disk reads and patch replay!).
5. **Unindexed O(N) Prefix Scans & 288-Tick Epoch Loops:** `get_all_defined_sporks` scans prefix `0x04||0x00` per momentum/recency check; `compute_pillar_delegations` (`election.rs:205`) scans all pillars, delegations, and ZNN balances from storage every 300s tick; `get_pillar_delegations_by_epoch` (`api_impl.rs:109-142`) loops across all **288 ticks** in an epoch; `get_momentum_before_time` (`ledger_store.rs:444-497`) binary-searches `MomentumProto` blobs on disk.
6. **IBD `AccountPool` Churn, Heap `BigInt` (129 Files) & Heap Preimage Hashing:** During initial block download (when the local mempool is completely empty), `ChainBridge` still deep-clones every `AccountBlock`, snapshots `AccountPool`, and runs `force_add_account_block_transaction`; `get_stable_account_store` allocates throwaway `MemDbManager`s on read misses; `num_bigint::BigInt` allocates heap `Vec<u32>` on every balance/fee/reward op; `ComputeHash` allocates intermediate `Vec<u8>` buffers; and `ValidateSendBlock` mutates `&mut AccountBlock.data` in place across 84 embedded contract methods.
7. **Artificial macOS File-Descriptor Caps (`leveldb.rs:61-82`):** Ported Go's `goleveldb` workaround capping cached SSTable FDs to `20` (`consensus`/`cache`) and `100` (`nom`) on macOS, causing severe open/close syscall thrashing past ~2M–5M momentums.

---

## 2. Architectural Decision Record (Accepted D1–D4 Baseline)

All four strategic architectural boundaries (`D1`–`D4`) have been **explicitly accepted** (Fable 5.2 xHigh **AGREED** with corrections `C1`–`C6`) and lock in the single dependency, storage, networking, cryptographic, and migration baseline for `zenon-rs` v2 (**`53 -> 15` direct workspace dependencies**, **`459 -> 73` external crates in `Cargo.lock`** (as built; Phase 8 budget `<= 75`, revised from the original `~56` estimate — see §7.2), **`0` duplicate crate versions**, and **100% wire, RPC, `ChangesHash`, and Bend formal parity**):

| ID | Decision Domain | Status & Accepted Baseline | Non-Selected / Contingency Alternatives | Locked Dependency Impact | Consensus / Wire Impact |
|---|---|---|---|---|---|
| **D1** | **Mutable State DB Engine** *(paired with hand-rolled `HeightLog` + `AtomicSnapFile` + Stage-5 Flusher)* | **ACCEPTED — Option S-B:** `redb 5.0.1` pure-Rust CoW B+Tree (`1` external crate, `0` `unsafe` mmap, `0` compaction threads, `~220` LOC `RedbEngine` behind `StateBackend` in `crates/zenon-store`), gated by the **Phase 1 Tip-Scale Exit Gate (`B4 + C5`)** | *Option S-A (Contingency):* Hand-rolled 4 KiB `CowBTree` (`0` crates, `~1,450` LOC behind `StateBackend`).<br>*Option S-C (Rejected):* Tuned `fjall 3.1.13` (`66` crates, `10x–30x` write amp, `FjallIterator` re-seek) | `fjall` (`66` crates) -> **`1` crate (`redb = "5"`)** + `0`-crate `HeightLog` & `AtomicSnapFile` | **None (`0` diffs).** Physical DB layout is node-local; `ChangesHash` is computed purely in RAM via `FlatOverlay`; monotonic `commit_tx_id: u64` persisted in `NomMeta`. |
| **D2** | **Post-`Libp2pSpork` P2P Transport** | **ACCEPTED — Option P2P-A:** Hand-rolled wire-exact libp2p-compatible stack (`TCP + /multistream/1.0.0 + Noise_XX_25519_ChaChaPoly_SHA256 [RFC 8439 + Wycheproof] + /yamux/1.0.0 + /ipfs/ping/1.0.0 + /ipfs/id/1.0.0 + /znn/kad/1.0.0 + /znn/eth/1`, `~2,060` LOC, `0` extra crates). **`rust-libp2p` is RETAINED until Phase 8** as the in-process reference for 3-way live interop (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`). | *Option P2P-B (Contingency):* Trimmed `rust-libp2p` isolated behind `ModernBackend` in `zenon-p2p` (`~245` lockfile crates) | `libp2p` + `libp2p-stream` (`349` subtree / `251` exclusive crates) evicted in **Phase 8** -> **`0` crates** (`Cargo.lock` drops **`459 -> 73` external crates, `-84%`** as built in Phase 8) | **100% Wire-Identical** with `go-zenon` (`go-libp2p`) & `go-zenon-v1`; accepts both secp256k1 and Ed25519 peer identities in Noise XX; verified on Yamux `256 KiB` flow control, `go-libp2p-kad-dht` `FIND_NODE`, and 3-way interop before Phase 8 removal. |
| **D3** | **Cryptographic Primitives Boundary** | **ACCEPTED — Option C-A:** Retain the `11` constant-time / hardware-accelerated (`ARMv8 CE` / `SHA-NI` / `AES-NI`) RustCrypto + OS CSPRNG crates (`sha3 [asm]`, `sha2`, `hmac`, `ed25519-dalek` [NO `batch`], `curve25519-dalek`, `k256`, `aes-gcm [no-default: aes,alloc]`, `aes`, `ctr`, `zeroize`, `getrandom`) + hand-roll `ripemd160`, `blake2b`, `argon2id`, `bip39`, `bech32` | *Option C-B (Rejected):* Hand-rolling scalar `Keccak-f[1600]` (`-sha3`), `Edwards` PTLC decompress, `secp256k1` verify/recover, and `BIP-340` (`~1,085` LOC, forfeits `4x–8x` hardware SHA3 intrinsics) | Locks **`11` crypto/CSPRNG direct crates** (`+ serde`, `serde_json`, `tokio [7 features]`, `redb` = **`15` total direct workspace deps**) | **100% Parity.** Wrapped behind consensus-pinned `zenon-common::crypto` adapters locked down by golden vectors + `arith_abi`/`bridge_swap` Bend laws. |
| **D4** | **Upgrade Execution Strategy** | **ACCEPTED — Option E-A (`spec/10` Bun Lesson #1):** Commit 0 foundation ledgers & tooling + clean bottom-up topological migration (`Phases 0–8`, `L0 -> L9.5`) on `refactor/v2-architecture` with prefix-gated CI (`PHASE_CRATES`) & per-commit Fable 5.2 xHigh sign-off | *Option E-B (Rejected):* Incremental in-place patching across legacy `Arc<dyn Db>` / `BigInt` traits (`~8,000+` LOC of throwaway conversion shims) | Deterministic single-trajectory eviction: **`53 -> 47 (P0) -> 48 (P1) -> 48 (P2) -> 47 (P3) -> 47 (P4) -> 45 (P5) -> 43 (P6) -> 17 (P7) -> 15 (P8)`** direct deps | Phases `0..6` gate `cargo check/clippy/test -p <L0..Lk>`, golden vectors, and Bend proofs/mutants; Phase 5 gates headless replay (`L0–L6.5`); Phase 7 unlocks full `--workspace`; Phase 8 performs atomic `bend_faults.rs` overlay + `rust-libp2p` eviction. |

### Architectural Rationale & Historical Notes on Accepted Baseline (`D1`–`D4`)

1. **`D1 = S-B` (`redb 5.0.1` CoW B+Tree + `HeightLog` + `AtomicSnapFile` + Phase 1 Tip-Scale Exit Gate):**
   - **Measured Mainnet Census (`h = 14,506,513`, `docs/BASELINE_MANIFEST.md` §3: `85,563,762` total keys, `20.89 GiB` uncompressed):** Sequential height-indexed logs (`0x66`: `14.51M` keys / `9.58 GiB` [`45.85%`], `0x77`: `14.51M` keys / `3.92 GiB` [`18.75%`], and `0x02`: `14.51M` keys / `3.37 GiB`) represent **`80.7%` of all DB bytes** and move cleanly out of the B-tree into our ~350-LOC hand-rolled **`HeightLog`** (`1.0x` write amplification, zero compaction), while `nodeDB`/`peerDB` move into ~120-LOC **`AtomicSnapFile`**. Meanwhile, hot mutable account state (`22,319` accounts) is only **`86,764` keys (`5.04 MiB`)**, whereas write-once random-hash indexes (`0x01`, `0x05`, `0x09`, `0x03||0x01`, `0x03||0x06`, `0x04||0x04`, `0x04||0x06`) account for **`28,136,765` keys (`49.75%` of ALL frontier keys, `1.53 GiB`)**! The **Phase 1 Tip-Scale Exit Gate (§4.3.3)** empirically replays `kv_trace_alphanet.bin` against a tip-scale preloaded `zenon-store` at batch sizes `256` / `1024` / `4096` (bounded by `64 MiB`) to decide whether immutable hash indexes and/or `0x03||0x02` account block bodies (`1.45 GiB`) move out of `redb` and lock cache/batch sizes from measured data.
   - `redb 5.0.1` (`edition = "2024"`, MSRV `1.90`) brings **only 1 normal transitive dependency** (`libc ^0.2.174` on Unix/WASI, `0` on Windows), `0` proc-macros, `0` `unsafe` `mmap` hazards, `0` background compaction threads, native `DoubleEndedIterator` (`ReadOnlyTable::range_owned()`), and dual-slot `fdatasync` crash safety. Because `RedbEngine` sits strictly behind `zenon_store::engine::StateBackend`, *Option S-A* (`CowBTree`, §4.3.3) remains a module-local zero-crate contingency without branching workspace counts.
2. **`D2 = P2P-A` (Wire-Exact Hand-Rolled Stack + Retained `rust-libp2p` Interop Harness Until Phase 8):**
   - **Industry Precedent:** Modern production Rust L1 clients have systematically moved away from monolithic `rust-libp2p` for focused wire stacks — notably **Polkadot/Parity (`litep2p`)**, **Paradigm's Reth**, and **Commonware**.
   - **Why Zenon Fits Purpose-Built P2P:** `libp2p 0.54` + `libp2p-stream` accounts for **`349` of `459` external crates (`76.0%` of `Cargo.lock`)** and `2,280` prod LOC (`+ 1,878` inline tests) of `SwarmShared` adapter glue (`zenon-p2p/src/libp2p/server.rs`), yet Zenon uses **zero** Gossipsub, QUIC, Relay, AutoNAT, WebRTC, or Bitswap — only stream-oriented `/znn/eth/1` and `/znn/kad/1.0.0` (`FIND_NODE`) plus `/ipfs/id/1.0.0` and `/ipfs/ping/1.0.0` over `TCP + /multistream/1.0.0 + Noise_XX_25519_ChaChaPoly_SHA256 + /yamux/1.0.0`. Because `Libp2pSpork` is not yet active on mainnet, `rust-libp2p` is **kept in-tree through Phase 7** so Phase 6–8 can run live 3-way interop (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`) across both secp256k1 and Ed25519 peer identities before evicting `libp2p`/`libp2p-stream` in Phase 8.
3. **`D3 = C-A` (Hardware-Accelerated Constant-Time RustCrypto Core):**
   - Unlike Go (`crypto/ed25519`, `crypto/sha256`, `crypto/aes` in stdlib), Rust's `std` ships zero cryptographic primitives. Retaining the `11` minimal RustCrypto + OS CSPRNG crates preserves constant-time secret-key execution (`Ed25519` Pillar signing, `secp256k1` RLPx/Noise identity, `AES-256-GCM` wallet encryption) and `ARMv8 CE` / `SHA-NI` / `AES-NI` / `sha3` `asm` hardware acceleration, while hand-rolling `ripemd160`, `blake2b`, `argon2id`, `bip39`, `bech32`, `Uint<N>`/`Int<N>`/`WireInt`, `protowire`, `RLP` (`zenon-common::rlp`), `hex`, and Go `base64` eliminates every consensus-quirk crate.
4. **`D4 = E-A` (Commit 0 Ledgers + Bottom-Up Topological Migration Without Adapter Shims):**
   - Landing all five Commit-0 ledgers, `crates/zenon-testkit`, `scripts/{loc_audit,check_dag,mutate_check}.py`, `rustfmt.toml`, and `refactor/**` CI before Phase 0 establishes a falsifiable baseline. Upgrading strictly bottom-up (`L0 -> L9.5` across Phases `0–8`) avoids ~8,000+ LOC of throwaway shims, gates each phase on prefix `L0..Lk` + Fable 5.2 xHigh adversarial review, and validates end-to-end execution early at Phase 5's headless replay harness (`L0–L6.5`).

---

## 3. Pillar 1 — Hand-Rolled Primitives & 3rd-Party Dependency Purge (`53 -> 15` Direct Deps)

### 3.1 Architectural Rationale: Why Hand-Rolled Primitives Are First-Class Infrastructure

In a consensus validator, a 3rd-party crate is not free abstraction — it is an **unpinned consensus dependency** whose upstream authors optimize for general RFC strictness rather than `go-zenon/dev` bug-for-bug wire compatibility. Elevating hand-rolled primitives to a core pillar solves three systemic problems simultaneously:

#### 1. Immunity to Silent Consensus Splits (Concrete Split Traps Observed in `go-zenon` / `zenon-rs`)

| # | Protocol Surface | Upstream 3rd-Party Crate Default Behavior | Mandatory `go-zenon` Consensus Rule (Silent Fork if Violated!) |
|---|---|---|---|
| **T1** | **ECDSA `RecoverPubkey`** (`Bridge`, `Swap.RetrieveAssets`, `Pillar.RegisterLegacy`) | `k256::ecdsa::VerifyingKey::recover_from_prehash` / high-level verifiers reject malleable **high-$S$** ($s > n/2$) signatures | `go-ethereum/crypto/secp256k1.RecoverPubkey` accepts **both low-$S$ and high-$S \in [1, n-1]$** and `recid \in 0..=3` (plus `swap_utils.go:162-163` uses wrapping `header.wrapping_sub(31)`). |
| **T2** | **BIP-340 Schnorr** (`PTLC` point-lock & claim) | `k256::schnorr::VerifyingKey::verify(msg, sig)` **SHA-256 hashes `msg`** before computing `BIP0340/challenge` | `btcec/v2/schnorr.Verify` takes a **pre-hashed raw 32-byte digest** directly into `H_tag("BIP0340/challenge", R_x \|\| P_x \|\| msg[32])` (`verify_raw` + exact `msg.len() == 32 && sig.len() == 64` check). |
| **T3** | **Ed25519 & Twisted Edwards** (Block sigs, `PTLC`, PR #350) | `ed25519_dalek::verify_strict` rejects non-canonical pubkey $A$ / torsion points; slice indexing panics if `pub.len() != 32` | Must use cofactorless RFC 8032 `[S]B == R + [k]A` accepting non-canonical $A$ ($y \in [2^{255}-19, 2^{255}-1]$, $(x=0, s=1)$) while rejecting non-canonical $R$ and `S >= L`; non-32B pubkey on `Momentum` MUST return `ErrMSignatureInvalid` (PR #350, never panic/`ErrVerifierInternal`); PTLC point-locks decompress via ZIP-215/`SetBytes` + reject `[8]P == O`. |
| **T4** | **Bech32 Address / ZTS** (`z1...`, `zts1...`) | `bech32 0.11` separates `Bech32` vs `Bech32m` types and `CheckedHrpstring::byte_iter()` sets `pad = false` | `btcutil@v1.1.3` encodes **BIP-173 Bech32 (`1`)**, but `Decode` **accepts BOTH Bech32 (`1`) AND Bech32m (`0x2bc830a3`)**, followed by `ConvertBits(5, 8, pad = true)` + post-conversion byte-length check (`20B` accepting 31/32-char payloads; `10B` accepting 15/16-char payloads). |
| **T5** | **Base64 Signatures / Keys** (`Bridge`, `Swap`) | `base64::engine::general_purpose::STANDARD` rejects `\r`/`\n` and rejects non-zero trailing padding bits before `=`/`==` | Go `encoding/base64.StdEncoding` **strips `\r` and `\n` anywhere** in the input and **accepts non-zero trailing pad bits** while requiring canonical `=`/`==` length (`len % 4 == 0`). |
| **T6** | **Argon2id Wallet KDF** (`wallet/password.go`) | `argon2` crate enforces `MIN_SALT_LEN = 8`, failing on `< 8`-byte salts | Go `golang.org/x/crypto/argon2.IDKey` imposes **no minimum salt length** (`0..7`-byte salts in `KeyFile` JSON must derive identically). |
| **T7** | **Signed 256/512-bit Division** (`dp/dp.go`, `pow/pow.go`) | Rust `/` truncates toward `0` (`Quo`), and `num_bigint::ToPrimitive::to_u64()` returns `None` above `u64::MAX` | `dp::next_resource_price` uses **Euclidean floor division (`Div` toward $-\infty$)** when `used < target` (`num < 0`), whereas `pow.go` uses **truncated `Quo` (`0`)** + low-64-bit wraparound `|x| mod 2^64` (`Uint64()`). Confusing the two causes an immediate `NextFusionPrice`/`NextWorkPrice` fork. |
| **T8** | **Wire Codecs (Proto / RLP / JSON)** | `prost` caps recursion at `100`, `serde_json` at `128`; `#[derive(RlpEncodable)]` flattens embedded structs & `Nonce` | Go permits `MaxDescendantDepth = 10_000` (must be iterative on fixed Rust stacks!), skips `AccountBlockProto` tag `16`, uses `fixed32` wire type `5` on `ProducerDetailProto`, RLP-encodes `AccountHeader` as nested `[Addr, [Hash, Height]]` and `Nonce` as `[[8B]]` (`0xc9 0x88 \|\| 8B`), enforces `MaxAmountDigits = 77`, and applies Unicode simple case-folding (`K` -> `k`, `ſ` -> `s`). |
| **T9** | **`GoRandV1` Pillar Election PRNG** (`consensus/election_algorithm.go`) | Standard Rust `rand` / Fisher–Yates `SliceRandom::shuffle` loops `i` from `n - 1` down to `1` (or `1..n`) using PCG/ChaCha | Go `math/rand` v1 Mitchell–Reeds 607-tap PRNG (`LEN=607, TAP=273`) seeds from `proof_height as i64` and **`Perm(n)` loops `i in 0..n`, calling `Int31n(1)` at `i = 0`** (consuming 1 PRNG tap before `i = 1`!). Skipping the `i = 0` tap forks every pillar election! |

#### 2. Eliminating `zenon-rs` v1's "Hybrid Duplication" Tax

Audit of `crates/*/src` revealed that `zenon-rs` v1 **already wrote custom Go-exact implementations** for Argon2id (`zenon-wallet/src/password.rs:62-431`, 370 LOC), iterative Protobuf (`zenon-nom/src/proto.rs`, 1,024 LOC), iterative RLP (`zenon-nom/src/rlp.rs`, 834 LOC), iterative JSON (`zenon-nom/src/json.rs`, 1,333 LOC + `zenon-genesis/src/json_decode.rs`, 1,624 LOC), Go CLI flags (`zenon-app/src/goflag.rs`, 687 LOC), UPnP/NAT-PMP (`zenon-p2p/src/legacy/nat/`, 1,260 LOC), `log15` formatting (`zenon-common/src/logs.rs`, 960 LOC), and JSON-RPC 2.0 server framing (`zenon-node/src/rpc/server/`, 5,551 LOC) — **yet kept `argon2`, `blake2`, `prost`, `prost-build`, `alloy-rlp`, `clap`, `libp2p/upnp`, `tracing`, `tracing-subscriber`, `axum`, `tower`, `tower-http`, `tokio-tungstenite`, `reqwest`, `url`, and `flate2` in `Cargo.toml`!** Purging these redundant crates simultaneously shrinks *both* `Cargo.lock` and our own adapter glue.

#### 3. Zero-Allocation Hot Paths (`0 allocs/op`) & Lockfile Collapse

Replacing heap-allocated `num_bigint::BigInt` (`Vec<u32>`), `SubDb` prefix `Vec<u8>` joins, `BTreeMap` overlays, and boxed futures/iterators with stack-value `[u64; 4]` `U256`, `[u8; 306]`/`[u8; 176]` hash buffers, `[u8; 128]` key buffers, and contiguous-arena `FlatOverlay` eliminates **tens of thousands of allocator calls per momentum** while collapsing `Cargo.lock` from **474 packages (`15` workspace incl. `0`-dep `zenon-testkit` + `459` external, `33` duplicate names)** to **`89` total packages (`73` external + `16` workspace, `0` duplicates, `-84%` external crates; as built in Phase 8 and frozen by `check_dag.py --phase 8` at `<= 75`)** under the accepted `D1=S-B + D2=P2P-A + D3=C-A` baseline. The original `~56` estimate left out the target-specific entries `Cargo.lock` always records (`windows-sys`, `windows-link`, `wasi`, `wasip2`, `wit-bindgen`, `r-efi`) and the full RustCrypto / `k256` / `serde` / `tokio` closures of the 15 locked crates (see §7.2 *Lockfile*).

---

### 3.2 Complete 53-Crate Master Audit & Disposition Table

Every one of the **53 external entries** in `Cargo.toml` (`lines 44–100`) is accounted for below:

| # | Workspace Crate & Current Spec (`Cargo.toml`) | Lockfile Subtree / Excl | Current Usage in `zenon-rs` v1 | Disposition | Concrete v2 Replacement & Target Module (`LOC`) |
|---:|---|---:|---|---|---|
| 1 | `sha3 = "0.10"` | `40` / `~2` | `Sha3_256` (`0x06`) & `Keccak256` (`0x01`) across all hashing & RLPx MACs | **Retain (`D3=C-A`, +`"asm"`)** | `sha3 = { version = "0.10", features = ["asm"] }` (verified `keccak 0.1.6` has `asm = []`, `build = false`, `0` extra crates) behind `zenon_common::crypto` value-cloning MAC/hash wrappers |
| 2 | `sha2 = "0.10"` | `39` / `~2` | `Sha256` (HTLC, Swap, RLPx KDF, BIP-39) & `Sha512` (SLIP-0010, PBKDF2) | **Retain** | Retain hardware-accelerated `sha2` (SHA-NI / ARMv8 CE) in `zenon-common`, `zenon-wallet`, `zenon-p2p` |
| 3 | `hmac = "0.12"` | `38` / `1` | `Hmac<Sha256>` (RLPx ECIES) & `Hmac<Sha512>` (SLIP-0010, BIP-39 PBKDF2) | **Retain** | Retain `hmac` (shares `digest` core with `sha2`/`sha3`, `1` thin crate) |
| 4 | `ripemd = "0.1"` | `38` / `1` | `Swap` & `Pillar.RegisterLegacy` Bitcoin `Hash160(pk)` (`zenon-common/src/crypto.rs`) | **Hand-Roll** | Pure-Rust 80-round `ripemd160` in `crates/zenon-common/src/crypto/ripemd160.rs` (`~140` LOC) |
| 5 | `blake2 = "0.10"` | `38` / `1` | `blake2b_256`/`blake2b_512` for Argon2id `H'` (`zenon-common/src/crypto.rs`) | **Hand-Roll** | Pure-Rust RFC 7693 12-round `blake2b` in `crates/zenon-common/src/crypto/blake2b.rs` (`~100` LOC) |
| 6 | `ed25519-dalek = { version = "2", features = ["rand_core"] }` | `54` / `~6` | Block/Momentum signing & RFC 8032 cofactorless `verify`, PTLC witness | **Retain** *(drop `"rand_core"`; **NO `"batch"`**)* | Construct `SigningKey::from_bytes(&seed)` via `getrandom`; **STRIKE `"batch"` / `batch_invert`** (consensus-unsound for cofactorless RFC 8032); strictly cofactorless `VerifyingKey::verify` (NEVER `verify_strict`) + **RETAIN per-thread raw-32B `VerifyingKey` LRU w/ negative entries** (per B6: unbiased `docs/BASELINE_MANIFEST.md` measured `18.06 µs` cold vs `16.12 µs` cached = **`+10.7%` > 5%**) |
| 7 | `curve25519-dalek = "4"` | `43` / `0` | PTLC `CompressedEdwardsY::decompress()` + `mul_by_cofactor()` (+ P2P-A Noise X25519) | **Retain** | Shared `ed25519-dalek` base; also provides Montgomery X25519 ECDH for P2P-A Noise XX (`0` extra crates!) |
| 8 | `k256 = { version = "0.13", features = ["ecdsa", "schnorr", "ecdh", "arithmetic"] }` | `56` / `~14` | Bridge/Swap high-S ECDSA recover, BIP-340 `verify_raw`, PTLC scalar mult, RLPx/Noise secp256k1 | **Retain** | Constant-time pure-Rust `secp256k1` wrapped behind strict high-S / `verify_raw` adapters in `zenon_common::crypto` |
| 9 | `argon2 = "0.5"` | `42` / `4` | Duplicate KDF in `zenon-wallet/src/password.rs:45-57` (fails on `<8B` salts!) | **Eliminate (0 new LOC!)** | Delete crate; promote existing `derive_argon2id_rfc9106` (`password.rs:62-431`) to sole Argon2id implementation |
| 10 | `aes-gcm = "0.10"` | `45` / `~6` | Wallet `KeyFile` `aes-256-gcm` (`aad = b"zenon"`, 12B nonce) | **Retain (`default-features = false`)** | `aes-gcm = { version = "0.10", default-features = false, features = ["aes", "alloc"] }` (eliminates duplicate `getrandom 0.2`!) |
| 11 | `aes = "0.8"` | `37` / `0` | RLPx `AES-128-CTR` / `AES-256-CTR` frame & ECIES cipher | **Retain** | Already transitive dependency of `aes-gcm` (`0` extra crates) |
| 12 | `ctr = "0.9"` | `36` / `1` | RLPx `Ctr128BE` stream cipher mode (`zenon-p2p/src/legacy/rlpx.rs`) | **Retain** | Thin generic CTR mode over `aes::cipher` (`1` tiny crate, `0` allocs) |
| 13 | `bip39 = { version = "2", features = ["zeroize"] }` | `16` / `4` | Mnemonic <-> entropy & seed in `zenon-wallet/src/keystore.rs` | **Hand-Roll** | Static `include_str!` 2048-word table + SHA-256 checksum + 25-LOC `PBKDF2-HMAC-SHA512` (`ZeroizeOnDrop`, `~115` LOC) |
| 14 | `bech32 = "0.11"` | `1` / `1` | Partial Bech32 polymod in `zenon-common/src/types/bech32_codec.rs` | **Hand-Roll** | Full BIP-173/350 polymod + `convert_bits(5,8,pad=true)` in `zenon-common/src/types/bech32.rs` (`~130` LOC) |
| 15 | `rand = "0.8"` | `32` / `~6` | Non-consensus jitter, IDs, key/nonce bytes (causes **3x duplicate** `rand`/`rand_core`/`getrandom`!) | **Replace w/ `getrandom`** | Add `getrandom = "0.3"` (`1` OS-syscall crate) for CSPRNG + 35-LOC stack `WyRand` for non-crypto shuffle/jitter |
| 16 | `zeroize = { version = "1", features = ["derive"] }` | `6` / `2` | Scrubbing `KeyStore` entropy/seed/mnemonic & Argon2id 64 MiB blocks on `Drop` | **Retain** | Mandatory compiler-barrier secret scrubbing resistant to LLVM dead-store elimination |
| 17 | `hex = "0.4"` | `1` / `1` | Hex encode/decode across `Hash`, RPC, CLI, tests | **Hand-Roll** | Const 256-byte LUT `encode_hex`/`decode_hex` into stack arrays or `String` (`zenon-common/src/encoding/hex.rs`, `~45` LOC) |
| 18 | `base64 = "0.22"` | `1` / `1` (x2 in lock!) | Bridge/Swap pubkeys & sigs, `AccountBlock.data`, RPC byte fields | **Hand-Roll** | Go `StdEncoding`-exact `\r\n`-stripping + permissive-trailing-bit codec (`zenon-common/src/encoding/base64.rs`, `~110` LOC) |
| 19 | `regex = "1"` | `5` / `5` | 7 trivial ASCII validation patterns across `abi`, `wallet`, `vm` (pillars, token, accelerator) | **Hand-Roll** | Pure-ASCII `const`/slice byte validators in `zenon-common/src/ascii.rs` & `zenon-abi` (`~90` LOC, `0` allocs) |
| 20 | `alloy-rlp = { version = "0.3", features = ["derive"] }` | `8` / `4` | Header helpers in `zenon-nom/src/rlp.rs` (already manual!) & `zenon-p2p` frames | **Hand-Roll (`L0`)** | Canonical RLP header/scalar/iterative codec in **`zenon-common::rlp`** (`L0`, `~180` LOC) — removes `zenon-p2p -> zenon-abi` DAG edge! |
| 21 | `num-bigint = { version = "0.4", features = ["serde"] }` | `11` / `~4` | Heap `BigInt` across 129 files (`Amount`, balances, weights, rewards, PoW, DP) | **Hand-Roll** | Const-generic stack `Copy` `Uint<const N: usize>` + `Int<const N: usize>` (`U256`/`U512`/`U768`/`I512`) + `WireInt` (`zenon-common/src/math/uint.rs`, `~500` LOC; `docs/NUMERIC_BOUNDS.md`) |
| 22 | `num-traits = "0.2"` | `2` / `1` | `Zero`/`One`/`ToPrimitive` traits for `BigInt` | **Eliminate** | Inherent `const ZERO`, `const ONE`, `is_zero()`, `low_u64()` methods on `Uint<N>`/`Int<N>` (`0` LOC) |
| 23 | `num-integer = "0.1"` | `3` / `1` | `Integer::div_floor` for `dp::next_resource_price` | **Eliminate** | Explicit `Int<N>::floor_div` (`Div` toward $-\infty$) vs `Int<N>::trunc_div` (`Quo` toward `0`) (`0` extra LOC) |
| 24 | `prost = "0.13"` | `10` / `4` (x2 in lock!) | Wire varint/tag helpers (`zenon-nom/src/proto.rs` is already hand-rolled!) + 8 tiny structs | **Hand-Roll** | `protowire` LEB128 + wire-type `0`/`1`/`2`/`3`/`4`/`5` (`fixed32`) codec (`zenon-common/src/protowire.rs`, `~180` LOC) |
| 25 | `prost-build = "0.13"` | `0` (orphaned) | **0 crates reference `prost-build`!** | **Eliminate (0 LOC)** | Delete orphaned entry from root `Cargo.toml` immediately |
| 26 | `bytes = "1"` | `1` / `0` | Buffer views in `prost`/`axum`/`tokio` | **Eliminate Direct** | Use `&[u8]` / `Box<[u8]>` / `Arc<[u8]>` directly across workspace crates (`tokio` keeps internal dep if needed) |
| 27 | `serde = { version = "1", features = ["derive"] }` | `5` / `~3` | Typed JSON serialization across 78 RPC schemas, `config.json`, golden vector tests | **Retain** | Zero-cost static visitor codegen for 78 RPC DTOs and golden-vector test suites |
| 28 | `serde_json = "1"` | `6` / `~4` | JSON-RPC payloads, `KeyFile`, `genesis.json`, `testdata/vectors/*.json` | **Retain** | Fast battle-tested JSON serializer paired with our Go-exact iterative `nom` / `config` pre-validators |
| 29 | `fjall = "3"` | **`66` / `20+`** | 5 LSM instances (`nom`, `cache`, `consensus`, `nodeDB`, `peerDB`) | **Replace w/ `redb` (`D1=S-B`)** | Replace all 5 `FjallDb` instances with `crates/zenon-store`: `HeightLog` (`~350` LOC, `0` crates) + `AtomicSnapFile` (`~120` LOC, `0` crates) + `redb = "5"` (`1` crate) unified 5-table `state.db` (gated by Phase 1 tip-scale exit gate) |
| 30 | `tokio = { version = "1", features = ["full"] }` | `24` -> **`11`** | Async I/O in `p2p`, `protocol`, `pillar`, `node`, `app` | **Trim & Isolate** | Trim prod features to `["rt-multi-thread", "net", "time", "sync", "signal", "io-util", "macros"]` (+ `"test-util"` in `[dev-dependencies]` only); evict from `L0`–`L6` |
| 31 | `tokio-util = { version = "0.7", features = ["rt", "codec"] }` | `34` / `~3` | Only `CancellationToken` (45 files) & `Framed` | **Hand-Roll** | `CancellationToken` over `Arc<(AtomicBool, tokio::sync::Notify)>` (`zenon-common/src/cancel.rs`, `~60` LOC) |
| 32 | `futures = "0.3"` | `16` / `~6` | `BoxFuture`, `futures::select!`, stream combinators | **Eliminate** | Native `tokio::select!`, RPITIT / concrete `TransportStream` enum, `std::future::Future` (`0` external crates) |
| 33 | `parking_lot = "0.12"` | `10` / `~6` | Sync `Mutex`/`RwLock`/`Condvar` across 93 files | **Hand-Roll Wrapper** | Poison-proof `std::sync::{Mutex, RwLock, Condvar}` newtypes (`zenon-common/src/sync.rs`, `~65` LOC; futex-backed in Rust 1.90!) |
| 34 | `arc-swap = "1"` | `2` / `2` | `SwitcherServer` active backend & `FrontierView` pointer | **Hand-Roll (0 `unsafe`)** | Zero-`unsafe` 16-slot cache-line-padded `RwLock<Arc<T>>` (`zenon-common/src/atomic_view.rs`, `~70` LOC — replaces hand-rolled QSBR!) |
| 35 | `lru = "0.12"` | `5` / `1` | Small bounded caches in `common`, `chain`, `consensus`, `protocol` | **Hand-Roll** | Contiguous slab-indexed `LruMap<K, V>` (`zenon-common/src/lru.rs`, `~100` LOC, `0` per-insert node allocs; `RandomState` for peer-keyed maps!) |
| 36 | `libp2p = { version = "0.54", ... }` | **`349` / `251`** | Post-`Libp2pSpork` transport in `zenon-p2p/src/libp2p/` | **Evict in Phase 8 (`P2P-A`)** | Hand-roll `P2P-A` in `crates/zenon-p2p/src/modern/` (`~2,060` LOC) in Phase 6; **retain `rust-libp2p` until Phase 8** as in-process 3-way live interop reference (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`), then evict (`-251` lockfile crates) |
| 37 | `libp2p-stream = "0.2.0-alpha"` | *(in #36)* | Raw `/znn/eth/1` stream opening on `libp2p` | **Evict in Phase 8 (`P2P-A`)** | Evicted alongside `libp2p` in Phase 8 after 3-way live interop sign-off |
| 38 | `socket2 = { version = "0.5", features = ["all"] }` | `12` / `1` (dup `0.5` vs `0.6`!) | UDP/TCP `SO_REUSEADDR` / buffer sizing in `zenon-p2p` | **Eliminate Direct** | `25`-LOC `libc::setsockopt` (`ws2_32` on Windows) helper in `zenon-p2p/src/net_opts.rs` (eliminates `socket2` 0.5/0.6 duplicate!) |
| 39 | `axum = { version = "0.8", features = ["ws"] }` | `108` / `~25` | HTTP `35997` & WS `35998` wrapper in `zenon-node/src/node/rpcstack.rs` | **Hand-Roll** | Minimal HTTP/1.1 + RFC 6455 WS server over `tokio::net::TcpListener` (`zenon-node/src/rpc/transport.rs`, `~650` LOC) |
| 40 | `tower = "0.5"` | `44` / `0` | **0 `.rs` imports anywhere in workspace!** | **Eliminate (0 LOC)** | Delete dead dependency from `Cargo.toml` immediately |
| 41 | `tower-http = { version = "0.6", features = ["cors", "trace"] }` | `79` / `~8` | **0 `.rs` imports anywhere in workspace!** (`CorsPolicy` was already hand-rolled!) | **Eliminate (0 LOC)** | Delete dead dependency from `Cargo.toml` immediately |
| 42 | `tokio-tungstenite = "0.26"` | `75` / `~12` (x2 in lock!) | Second redundant WS codec in `zenon-node/src/rpc/server/websocket.rs` | **Hand-Roll** | Unified into the ~650-LOC RFC 6455 WS codec (`<=15 MiB` frame, ~45-LOC SHA-1 `Sec-WebSocket-Accept`) |
| 43 | `reqwest = { version = "0.12", ... "rustls-tls" }` | **`146` / `~55`** | Localhost HTTP JSON-RPC test/fuzzer client (`znnd` makes **0** outbound HTTPS calls!) | **Hand-Roll** | ~80-LOC HTTP/1.1 POST JSON-RPC client over `tokio::net::TcpStream` (drops `rustls`, `ring` x2, `h2`, `hyper-util`!) |
| 44 | `clap = { version = "4", features = ["derive", "env"] }` | `21` / `14` | **100% dead code** in `zenon-app/src/action_{license,version}.rs` (`goflag.rs` parses CLI!) | **Eliminate (0 LOC)** | Delete 2 unused functions & remove `clap` from `Cargo.toml` |
| 45 | `thiserror = "2"` | `6` / `2` (x2 in lock!) | `#[derive(Error)]` in 22 files | **Hand-Roll Macro** | Declarative `define_error!` macro in `zenon-common/src/errors.rs` (`~40` LOC; `0` proc-macros, drops `thiserror-impl`/`syn`) |
| 46 | `anyhow = "1"` | `1` / `1` | Generic `Result` in 11 files in `zenon-app` | **Eliminate** | Typed `AppError` enum in `zenon-app` (`0` external crates) |
| 47 | `tracing = "0.1"` | `10` / `2` | Log macros (`logs.rs` already implements custom `log15` formatting!) | **Hand-Roll (0 `unsafe`)** | `ChannelLogger` over a `std::sync::mpsc::channel` that holds at most `4,096` lines + `zinfo!`/`zwarn!`/`zerror!` macros (`zenon-common/src/logs.rs`, `~200` LOC) |
| 48 | `tracing-subscriber = { version = "0.3", ... }` | `26` / `6` | Global subscriber + brittle `MockTracingSubscriber` string-scraping in `MockZenon` | **Eliminate** | Replaced by `ChannelLogger` per-instance `LogSink` + typed `ExecutionReceipt` in `MockNode` |
| 49 | `fs2 = "0.4"` | `5` / `1` | DataDir `.lock` / `ZENON.LOCK` exclusive file locking (3 files) | **Eliminate (Stdlib!)** | Rust 1.90 stdlib `std::fs::File::try_lock()` (`zenon-common/src/fs_lock.rs`, `~15` LOC, `0` crates!) |
| 50 | `flate2 = "1"` | `7` / `3` | Optional HTTP `Accept-Encoding: gzip` on JSON-RPC responses (`rpcstack.rs`) | **Hand-Roll** | ~240-LOC RFC 1952 gzip + RFC 1951 fixed-Huffman LZ77 compressor in `zenon-node/src/rpc/gzip.rs` (`0` crates) |
| 51 | `sysinfo = "0.33"` | `32` / `10` | Single RPC endpoint `stats.osInfo` (`rpc/api/stats.rs`) | **Hand-Roll** | Zero-`unsafe` `zenon-node/src/os_info.rs`: `/proc` + `/etc/os-release` (Linux), absolute `/usr/sbin/sysctl` + `/usr/bin/vm_stat` (+ `/usr/bin/sw_vers` fallback) (macOS), static facts cached once and `memoryFree` cached `1 s` single-flight on `spawn_blocking` (§3.3.10); Windows/other report `os` + `numCPU` only (no Win32 FFI under `#![forbid(unsafe_code)]`) |
| 52 | `url = "2"` | `36` / `~14` | Only **3 `Url::parse` calls** in `rpc/server/{client,http,websocket}.rs` | **Hand-Roll** | ~50-LOC `http://` & `ws://` host/port/path parser (eliminates `idna` + ICU Unicode tables!) |
| 53 | `tempfile = "3"` | `35` / `~5` | Leaked into prod `[dependencies]` of `zenon-wallet` (`keyfile.rs`) & `fjall` | **Evict from Prod** | `KeyFile` already writes `.keyfile-<rand>.tmp` in `wallet_dir`; replace test tempdir with 40-LOC RAII `ScratchDir` (`0` crates) |

#### Locked `[workspace.dependencies]` Manifest (`15` Direct Crates, As Built After Phase 8)

```toml
# zenon-rs v2 [workspace.dependencies] manifest as built (Accepted D1=S-B + D2=P2P-A + D3=C-A):
# 15 direct external crates -> 73 external crates in Cargo.lock (0 duplicate versions, -84% vs
# v1's 459); `python3 scripts/check_dag.py --phase 8` enforces <= 15 / <= 75 / 0.
# (Plus zero-dep dev-only `zenon-testkit` in crates/zenon-testkit; `libp2p`+`libp2p-stream`
# were evicted in Phase 8 Wave A after the 3-way interop sign-off.)
sha3 = { version = "0.10", features = ["asm"] } # Verified keccak 0.1.6 asm=[], build=false, 0 extra crates
sha2 = "0.10"
hmac = "0.12"
# `std` is off on `ed25519-dalek` / `k256`: their `std` features enable `rand_core/std` ->
# `getrandom 0.2`, a duplicate of the workspace's `getrandom 0.3` (0-duplicate gate).
# `k256/precomputed-tables` needs `k256/std`, so it is off too (it only speeds generator
# multiplication in signing / key derivation, not verification). NO "rand_core", NO "batch".
ed25519-dalek = { version = "2", default-features = false, features = ["fast", "zeroize"] }
curve25519-dalek = { version = "4", default-features = false, features = ["alloc", "precomputed-tables", "zeroize"] }
k256 = { version = "0.13", default-features = false, features = ["ecdsa", "schnorr", "ecdh", "arithmetic"] }
aes-gcm = { version = "0.10", default-features = false, features = ["aes", "alloc"] } # Eliminates dup getrandom 0.2
aes = "0.8"
ctr = "0.9"
getrandom = "0.3"
zeroize = { version = "1", features = ["derive"] }
serde = { version = "1", features = ["derive"] }   # lockfile pinned to 1.0.228 (1.0.229's serde_derive moves to syn 3)
serde_json = "1"
redb = "5"
tokio = { version = "1", default-features = false, features = ["rt-multi-thread", "net", "time", "sync", "signal", "io-util", "macros"] } # "test-util" dev-deps only; tokio-macros pinned to 2.7.1
```

---

### 3.3 Exact Engineering Specifications for Every Hand-Rolled Primitive

#### 3.3.1 Fixed-Width Stack Consensus Arithmetic: `Uint<N>`, `Int<N>` & `WireInt` (`crates/zenon-common/src/math/uint.rs`, `~500` LOC — B5 & `docs/NUMERIC_BOUNDS.md`)

Replaces `num-bigint`, `num-integer`, and `num-traits` across all 129 files with **zero heap allocations (`Copy`, stack-resident)** over a single const-generic representation backed by one shared slice-based Knuth Algorithm D `div_rem` kernel (stable Rust compatible via explicit output-width signatures + `const` asserts; every callsite bit-width is mechanically proven in [`docs/NUMERIC_BOUNDS.md`](NUMERIC_BOUNDS.md)):

```rust
/// Fixed-width unsigned integer in little-endian u64 limbs: value = sum(limbs[i] * 2^(64*i)).
/// Shared slice-based Knuth Algorithm D `div_rem_slices` handles all widths with zero code duplication.
#[repr(C)]
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
pub struct Uint<const N: usize>(pub [u64; N]);

pub type U256 = Uint<4>;   // Canonical balances, prices, ABI uint256
pub type U512 = Uint<8>;   // Reward / stake / bridge / swap / DP intermediates (up to 448 bits)
pub type U768 = Uint<12>;  // Extreme Liquidity reward intermediate (liquidity.rs:1020, up to 528 bits)

/// Fixed-width signed magnitude integer for Dynamic Plasma deltas, chainPlasma, and ABI two's-complement math.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Int<const N: usize> {
    pub neg: bool, // Invariant: false when mag == Uint::<N>::ZERO
    pub mag: Uint<N>,
}
pub type I512 = Int<8>;

/// Wire-exact signed/arbitrary-width integer for `AccountBlock.amount` and `GenesisConfig`:
/// inline stack U256 + `neg: bool` for 99.9999% of inputs, rare Box<[u8]> fallback ONLY for >= 2^256
/// untrusted wire inputs so `BigIntToBytes` never truncates >= 2^256 and verifier/RLP/genesis can
/// reject negative (`ErrABAmountNegative`, `RlpNegativeAmount`) and > 2^256-1 values identically to Go.
#[derive(Clone, Eq, PartialEq)]
pub enum WireInt {
    Inline { neg: bool, mag: U256 },
    OversizedBe { neg: bool, be_mag: Box<[u8]> }, // Canonical minimal big-endian, len > 32, leading byte != 0
}
```

**Mandatory Behavioral Contracts (`docs/NUMERIC_BOUNDS.md` & `Bend arith_abi` Verified):**
1. **Comparison (`Ord`):** Lexicographic from most-significant limb `limbs[N - 1]` down to `limbs[0]`.
2. **Checked & Explicit-Width Widening Arithmetic (NO Silent Overflow!):**
   - `Uint<N>::checked_add`, `checked_sub`, `saturating_sub`, `widening_mul_into<const M: usize, const R: usize>(self: Uint<N>, rhs: Uint<M>) -> Uint<R>` with `const { assert!(R >= N + M); }` (stable Rust compatible!).
   - `Uint<N>::div_rem(self, divisor: Uint<N>) -> (Uint<N>, Uint<N>)`: shared slice-based Knuth Algorithm D over `u64` limbs using `u128` trial quotients; panics only on `divisor == 0` (callers guard `0` explicitly).
   - **Hard-Error Overflow Law & Single Allowed Wrap Boundary:** Wrapping modulo `2^256` is permitted **ONLY** at `abi::pack` (`U256(n)` masking e.g. `LiquidityStakeMethod`'s 259-bit `12 * amount`, matching `go-zenon/vm/abi/numbers.go:44-46`). Any unexpected numeric-bound overflow anywhere else returns **`ExecError::VmRunPanic` / hard error (NEVER `Revert`, NEVER silent wrap)**!
   - **`GenesisConfig` Validation (`check_genesis`):** Uses `WireInt` so `check_genesis` rejects `None`, negative values (`neg == true`), and `> 2^256 - 1` (`OversizedBe`) identically to Go.
   - **`add_chain_plasma` (`chain/account/plasma.rs:24`):** Stored value is 32-byte unsigned (`U256`), addend is signed `i64` -> compute wide signed sum in `I512` and store the resulting magnitude (`sum.mag.to_bytes32()`), matching Go's `BigIntToBytes` magnitude encoding.
3. **`trunc_div` (`Quo`) vs. `floor_div` (`Div`) — Explicit Named Methods (`NO` ambiguous `std::ops::Div` on `Int<N>`!):**
   - `I512::trunc_div(self, rhs: I512) -> I512` (**Go `big.Int.Quo`**, truncates toward `0`): `q_mag = self.mag / rhs.mag`, `neg = (self.neg ^ rhs.neg) && !q_mag.is_zero()`. Used in `zenon-pow`.
   - `I512::floor_div(self, rhs: I512) -> I512` (**Go `big.Int.Div` when `rhs > 0`**, Euclidean division $0 \le r < |b|$): compute `(q, r) = self.mag.div_rem(rhs.mag)`. When `self.neg && !rhs.neg && !r.is_zero()`, return `-(q + 1)`! Mandatory in `dp::next_resource_price` (`used_plasma < target_plasma`).
4. **Byte & Limb Conversions:**
   - `U256::to_bytes32(self) -> [u8; 32]`: Big-endian 32-byte left-padded (`0 -> [0u8; 32]`), matching `common.BigIntToBytes` for all canonical state balances (`[0x08]`, `[0x03]||zts`, `[0x05]` plasma) and `AccountBlockProto.amount`.
   - `U256::to_minimal_be<'a>(&self, scratch: &'a mut [u8; 32]) -> &'a [u8]`: Writes big-endian bytes and strips leading `0x00`s (`0 -> &[]`), matching `big.Int.Bytes()` for `ConsensusPointProto.weight`/`totalWeight`, `PillarDelegationProto.weight`, RLP `Amount`, and pre-`DynamicPlasmaSpork` ECDSA coordinates (PR #347).
   - `Uint<N>::low_u64(self) -> u64`: Returns `self.0[0]` (`|x| mod 2^64`), matching Go `big.Int.Uint64()` (magnitude-only wraparound, B11 `#1`) without failing above `u64::MAX`.
   - **PR #346 PoW Target Math (`zenon-pow/src/pow.rs`):**
     - `difficulty == 0 -> [0u8; 8]`.
     - Unsigned (`check_pow_nonce`): `const TWO_64: u128 = 1u128 << 64; let q = TWO_64 / (difficulty as u128); let target = TWO_64.wrapping_sub(q) as u64;` (`to_le_bytes()`).
     - Legacy (`check_pow_nonce_legacy` for historical pre-DP replay when `difficulty >= 1 << 63`): `let d_signed = (difficulty as i64) as i128; let q: i128 = (1i128 << 64) / d_signed;` (Rust `/` truncates toward `0`, matching `Quo`!); `let x: u128 = ((1i128 << 64) - q) as u128; let target = x as u64;` (`2^63 -> 2`, `2^64 - 2 -> 2^63`, `2^64 - 1 -> 0`).

#### 3.3.2 `protowire` Iterative Protobuf v3 Wire Codec (`crates/zenon-common/src/protowire.rs`, `~180` LOC)

Replaces `prost` and `prost-build`:
- **Primitives:** `encode_varint(v: u64, buf: &mut Vec<u8>)`, `decode_varint(src: &mut &[u8]) -> Result<u64, ProtoError>` (max 10 bytes; 10th byte `> 0x01` rejected as `VarintOverflow`), `decode_tag(src) -> Result<(u32, WireType), ProtoError>` (`field_number == 0` rejected).
- **Supported Wire Types:** `0` (`Varint`), `1` (`Fixed64`), `2` (`Bytes`), `3`/`4` (`StartGroup`/`EndGroup` — skipped iteratively with an independent `MAX_GROUP_DEPTH = 10_000` counter), `5` (`Fixed32` — 4-byte little-endian `u32`, required for `ProducerDetailProto.{factual_num, expected_num}`).
- **Proto3 & `go-zenon` Parity Rules:** Omit default scalars (`0`, `""`, `&[]`); unknown field tags and mismatched wire types skip cleanly via `skip_field_iterative`; `AccountBlockProto` skips tag `16` (`15 = fused_plasma`, `17 = difficulty`); `AccountBlockProto::decode` uses an explicit heap `Vec<DecodeFrame>` work-stack capped at `MAX_DESCENDANT_DEPTH = 10_000` (`0` recursion on thread stack).

#### 3.3.3 Canonical Iterative RLP Codec (`crates/zenon-common/src/rlp.rs`, `~180` LOC — `L0`)

Replaces `alloy-rlp` (`0.3` + `alloy-rlp-derive`) and lives in **`zenon-common::rlp` (`L0`)** so `zenon-p2p` (`L2`) does NOT depend on `zenon-abi` (`L1`):
- **Header Byte Decoding (`decode_header`):**
  - `0x00..=0x7f`: 1-byte string payload (`b`).
  - `0x80..=0xb7`: string of length `len = b - 0x80`; **if `len == 1 && next_byte < 0x80`, reject (`NonCanonicalSingleByte`)**.
  - `0xb8..=0xbf`: string with `len_of_len = b - 0xb7` big-endian length bytes; **reject if leading length byte is `0x00` or `len < 56` (`NonCanonicalLength`)**.
  - `0xc0..=0xf7`: list of payload length `b - 0xc0`.
  - `0xf8..=0xff`: list with `len_of_len = b - 0xf7` big-endian length bytes; **reject if leading length byte is `0x00` or `len < 56`**.
- **Struct-Specific Rules:** `u64` / `U256` RLP scalars reject leading zero bytes (`0 -> 0x80`); `AccountHeader` encodes as `[Address[20], [Hash[32], Height]]`; `Nonce` encodes as 1-element list `[[8B]]` (`[0xc9, 0x88, b0..b7]`); `Momentum` omits `Timestamp`/`producer` and trims trailing `0` `NextFusionPrice`/`NextWorkPrice`; `DetailedMomentum` rejects `0x80` nil; `AccountBlock` decodes iteratively with max depth `10,000` and `10 MiB` frame cap.

#### 3.3.4 Bech32 / Bech32m + `ConvertBits(pad=true)` (`crates/zenon-common/src/types/bech32.rs`, `~130` LOC)

Replaces `bech32`:
- `CHARSET = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l"`, 128-byte reverse LUT, `polymod` with generator `[0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3]`.
- Rejects mixed case, length `< 8` or `> 90`, non-ASCII (`< 33` or `> 126`), missing `'1'` separator.
- **Encode:** Always computes checksum against BIP-173 `BECH32_CONST = 1` with `convert_bits::<8, 5>(bytes, true)`.
- **Decode:** Accepts `polymod == 1` (Bech32) **OR** `polymod == 0x2bc830a3` (Bech32m), then runs **`convert_bits::<5, 8>(fe32s, pad = true)`** (appending `(acc << (8 - bits)) & 0xff` when `bits > 0`!) and validates output byte length (`20` for `"z"`, `10` for `"zts"`).

#### 3.3.5 Const-LUT `hex` & Go-Exact `StdEncoding` `base64` (`crates/zenon-common/src/encoding/`, `~155` LOC)

- **`hex.rs` (`~45` LOC):** Branchless nibble encode + 256-entry `HEX_DEC_LUT: [u8; 256]` (`0xff` invalid), `encode_hex_stack<const N: usize, const M: usize>(&[u8; N]) -> [u8; M]` (`0` heap allocs for `Hash` display/JSON).
- **`base64.rs` (`~110` LOC):** Standard RFC 4648 alphabet (`A-Za-z0-9+/=`). On decode: single-pass iterator skipping `\r` (`0x0d`) and `\n` (`0x0a`); requires remaining symbol count `% 4 == 0` (`=` only in final 1 or 2 slots); decodes 24-bit groups **without rejecting non-zero unused low bits** on `xxx=` (2 low bits) or `xx==` (4 low bits), matching `encoding/base64.StdEncoding` 100%.

#### 3.3.6 `blake2b` (RFC 7693), `argon2id` (RFC 9106), `bip39` & `ripemd160` (`~355` New LOC)

- **`blake2b.rs` (`~100` LOC):** RFC 7693 64-bit `Blake2b` state (`h: [u64; 8]`, 128B block buffer, 128-bit byte counter `t`, 12 rounds of `G` with `SIGMA[10][16]`), supporting arbitrary output length `1..=64` (`blake2b_256` & `blake2b_512`) and incremental streaming for Argon2id `H'`.
- **`password.rs` (`0` new LOC — delete `argon2` crate):** Promote existing `derive_argon2id_rfc9106` (`t=1, m=65536 KiB, p=4, out=32`, `Zeroize` on 1,024-byte `Block` vector) to the sole `derive_argon2id_key` implementation, handling `0..=u32::MAX` salt lengths uniformly.
- **`bip39.rs` (`~115` LOC + embedded `english.txt`):** Compile-time sorted `[&'static str; 2048]` wordlist (`binary_search` in `<= 11` comparisons), `128/160/192/224/256`-bit entropy + `SHA256(entropy)[0]` top `ENT/32` checksum bits, and 2,048-iteration `PBKDF2-HMAC-SHA512(mnemonic_nfkd, "mnemonic", 64)` (`ZeroizeOnDrop` on entropy, mnemonic, and 64B seed).
- **`ripemd160.rs` (`~140` LOC):** Dual 5-word left/right 80-round parallel pipelines (`f0..f4`, `RL`/`RR`, `SL`/`SR`, little-endian finalization) for `Hash160(pk) = RIPEMD160(SHA256(pk))`.

#### 3.3.7 Minimal `tokio` HTTP/1.1 + RFC 6455 WebSocket JSON-RPC Server & Client (`crates/zenon-node/src/rpc/transport/`, `~970` LOC Total)

Replaces `axum`, `tower`, `tower-http`, `tokio-tungstenite`, `reqwest`, `url`, and `flate2` (~185 transitive crates):
- **HTTP/1.1 Server (`http_transport.rs`, `~320` LOC):** Accepts `TcpStream` (`set_nodelay(true)`, global `1,024` connection cap). Parses request line & headers into a `8 KiB` stack/reused buffer (`max 64` headers). Enforces `VHostPolicy` (`Host`) and `CorsPolicy` (`Origin` + `OPTIONS` preflight). **Acquires `256`-permit `Semaphore` (`try_acquire`) BEFORE reading body** (returning HTTP `503` with JSON-RPC `-32005` immediately on exhaustion). Rejects `Content-Length > 5_242_880` (`5 MiB`) or chunked bodies exceeding `5 MiB` with `413`. Supports HTTP/1.1 keep-alive and optional `Accept-Encoding: gzip` via `gzip.rs` (`~240` LOC RFC 1952 CRC32 + RFC 1951 fixed-Huffman encoder).
- **RFC 6455 WebSocket Server (`ws_transport.rs`, `~330` LOC):** Handles `Upgrade: websocket` (`Sec-WebSocket-Version: 13`, computing `Base64(SHA1(key || "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"))` via a 45-LOC FIPS 180-4 SHA-1 helper used exclusively for RFC 6455). Enforces per-IP connection cap (`WsConnLimiter`), mandatory client masking bit (`1002 Protocol Error` if unmasked), fragmented frame continuation up to **`15 MiB`** (`1009 Message Too Big` above `15 MiB`), interleaved `Ping` -> `Pong` (`<= 125B`) and `Close` handshake, strict UTF-8 check on `Text` frames, and split reader/writer halves connected via bounded `mpsc` notification queue (never holding any lock across socket `.await`).
- **Localhost HTTP/WS Test & Fuzzer Client (`client_transport.rs`, `~80` LOC):** Lightweight JSON-RPC 2.0 client over `tokio::net::TcpStream` supporting `http://` POST and `ws://` subscriptions for in-repo tests and `mixed-testnet-fuzzer` (`0` TLS/rustls/ring bloat).

#### 3.3.8 Zero-`unsafe` Stdlib Concurrency, Striped `AtomicView`, `LruMap`, `ChannelLogger`, `DirLock` & `define_error!` (`crates/zenon-common/src/`, `~550` LOC Total)

- **`sync.rs` (`~65` LOC):** `pub struct Mutex<T>(std::sync::Mutex<T>);` and `pub struct RwLock<T>(std::sync::RwLock<T>);` recovering poison via `.unwrap_or_else(PoisonError::into_inner)` + optional debug-build `LockRank` tracking (§7.1).
- **`cancel.rs` & `task.rs` (`~140` LOC):** `CancellationToken` (`AtomicBool` + `tokio::sync::Notify` + child propagation) and `TaskGroup` (explicit `spawn_async` / `spawn_os_thread` with deterministic `cancel_and_join_all()`).
- **`atomic_view.rs` (`~70` LOC — Zero-`unsafe` Striped `RwLock<Arc<T>>`):** Replaces `arc-swap` AND hand-rolled QSBR `AtomicPtr` with **`[CacheLinePadded<RwLock<Arc<T>>>; 16]`**: readers select a stripe by thread-local index, take an uncontended shared read lock for 1 `Arc::clone`, and drop immediately; writers update all 16 stripes sequentially on `store(new_arc)` (infrequent batch commit / switcher cutover). `0` lines of `unsafe`, zero ABA/reclamation hazards, and natural `Arc` drop lifetime for pinned `FrontierView` snapshots!
- **`lru.rs` (`~100` LOC):** Contiguous `Vec<LruNode<K, V>>` doubly-linked via `u32` indices + `HashMap<K, u32, S>`, `0` heap allocations after warm-up (`S = RandomState` by default for peer-keyed / network-reachable caches; randomized `WyHash64` only for trusted internal caches per §3.3.9 C6).
- **`logs.rs` (`~200` LOC — Zero-`unsafe` Bounded Channel Logger):** `ChannelLogger` backed by **`std::sync::mpsc::channel`** and a count of what waits in it (replacing the hand-rolled lock-free ring buffer) drained by one background OS thread holding a `64 KiB` write buffer (`250ms` periodic flush; immediate flush on `WARN`/`ERROR`/`CRIT`; since `go-zenon-v1` parity the lines go to stderr only, every level but `CRIT` is flushed like `INFO`, and `CRIT` waits until it is written, but at most 2 s; beyond `4,096` waiting lines everything else is dropped, with an atomic drop counter, rather than stalling callers; text that is no log line has `256` places more), plus an optional per-node `Arc<dyn LogSink>` for tests.
- **`fs_lock.rs` (`~15` LOC):** Exclusive non-blocking file lock via Rust 1.90 `std::fs::File::try_lock()` (`FileLockError::Contended`).
- **`errors.rs` (`~40` LOC):** Declarative `define_error!` macro implementing `Display`, `Error`, `From`, and `CodedError { fn error_code(&self) -> i32 }`.

#### 3.3.9 `GoRandV1` Deterministic Consensus PRNG (`crates/zenon-consensus/src/go_rand.rs`, `360` LOC), `WyRand` (`~35` LOC) & Hash Flooding Defense (`C6`)

- **`GoRandV1` (Already hand-rolled & retained 1:1 for Pillar Elections):** Exact port of Go `math/rand` v1 Mitchell–Reeds additive lagged Fibonacci generator (`LEN = 607`, `TAP = 273`, `MASK = (1i64 << 63) - 1`, `A = 48271`, `Q = 44488`, `R = 3399`, `RNG_COOKED: [i64; 607]`):
  - `seed(proof_height as i64)`: normalizes `s = seed % 2_147_483_647; if s < 0 { s += 2_147_483_647; } if s == 0 { s = 89_482_311; }`, runs Park–Miller Lehmer warm-up XOR-multiplying against `RNG_COOKED`, and initializes `tap = 0`, `feed = LEN - TAP` (`334`).
  - `int63()` advances `tap`/`feed` modulo `607` (`vec[feed] = vec[feed].wrapping_add(vec[tap])`).
  - `int31n(n: i32) -> i32`: power-of-two fast path `if n & (n - 1) == 0 { return self.int31() & (n - 1); }`, else rejection-samples `v = self.int31()` against `max = i32::MAX - (1u32 << 31).wrapping_rem(n as u32) as i32`.
  - **CRITICAL `perm(n)` Tap Law:** Loops `for i in 0..n { let j = self.int31n((i + 1) as i32) as usize; m[i] = m[j]; m[j] = i; }` — **at `i = 0`, `int31n(1)` MUST execute to consume 1 PRNG tap** before `i = 1`!
- **`WyRand` (`zenon-common/src/rand.rs`, `~35` LOC):** Seeded from `getrandom::fill`, provides `u64` non-cryptographic jitter/shuffling in P2P/RPC (`0` `rand` crates).
- **Hash Flooding Defense (`C6` — Mandatory Split Between Network-Reachable and Internal Maps):**
  - **ALL peer-keyed and network-reachable maps** (P2P `PeerSet`, `BroadcastQueue` known-hash LRUs, `Downloader` rings, `rejected_candidates`, `AccountPool` mempool maps, RPC subscription/session tables, `NodeDb`/`PeerDb`, and per-thread raw-32B `VerifyingKey` LRU) **MUST use `std::collections::hash_map::RandomState`** (SipHash-1-3, completely immune to the WyHash `first_8_bytes == secret[1]` zero-multiply collision family!).
  - **Internal trusted-key maps** (`HotStateCache` shard keys, `FlatOverlay::OpenIndex`) use `WyHash64` with **all 4 secret words (`secret[0..4]`) randomized per process from `getrandom::fill`** (forcing valid odd/Hamming-weight secret constants at init — never static hardcoded WyHash constants!).
  - **Mandatory Regression Test:** Unit suite in `zenon-common` MUST include an explicit regression test constructing keys targeting the `first_8_bytes == secret[1]` zero-multiply family and verifying both `RandomState` immunity and randomized-secret `WyHash64` collision resistance.

#### 3.3.10 Zero-Regex ASCII Validators (`~90` LOC), URL Parser (`~50` LOC), Platform `osInfo` (`~120` LOC) & RFC 8439 `ChaCha20-Poly1305` (`~160` LOC)

- **7 Pure-ASCII Byte Validators (`zenon-common/src/ascii.rs` & `zenon-abi/src/parse.rs`, replacing `regex` #19):**
  1. **Pillar Name:** `1..=40` bytes matching `^[a-zA-Z0-9]+([._-][a-zA-Z0-9]+)*$` (no leading, trailing, or consecutive `.`/`_`/`-`).
  2. **Token Name:** `1..=40` bytes matching `^[a-zA-Z0-9]+([._ -][a-zA-Z0-9]+)*$`.
  3. **Token Symbol:** `1..=10` uppercase ASCII alphanumeric `^[A-Z0-9]+$` (rejecting reserved `"ZNN"` / `"QSR"` on user issue).
  4. **Token Domain:** `<= 253`-byte ASCII FQDN with `.`-separated labels (`1..=63` `[a-zA-Z0-9-]`, alphanumeric start/end) and final alphabetic TLD `>= 2` chars.
  5. **Accelerator Project URL:** `2..=2083` printable ASCII bytes starting with `http://` or `https://` with non-empty host.
  6. **Wallet BIP-44 Path:** Exact prefix `m/44'/73404'/` + canonical decimal `u32` (`0` or `[1-9][0-9]*`) + trailing `'`.
  7. **ABI Type Specifier:** Exact lexer for `(u?int)(8|16|...|256)`, `bytes(1..=32)?`, `address`, `tokenStandard`, `hash`, `bool`, `string`, and `[N]` / `[]` array suffixes.
- **HTTP/WS Endpoint URL Parser (`zenon-node/src/rpc/url.rs`, `~50` LOC, replacing `url` #52):** Splits `(scheme @ ("http" | "ws"), host_or_ipv6_bracket, port_u16, path_str)` without pulling `idna`/ICU tables.
- **Platform `osInfo` (`zenon-node/src/os_info.rs`, replacing `sysinfo` #51 for `stats.osInfo`; as built in Phase 7):** Populates `os`, `platform`, `platformFamily`, `platformVersion`, `kernelVersion`, `memoryTotal`, `memoryFree`, `numCPU`, and `numGoroutine` with gopsutil field semantics and **zero `unsafe`** (the crate is `#![forbid(unsafe_code)]`, so the originally planned `libc::uname` / `sysctlbyname` / `vm_statistics64` / `GlobalMemoryStatusEx` / `RtlGetVersion` FFI is not used):
  - **Linux:** `/etc/os-release` (`ID`, `ID_LIKE` -> gopsutil `getPlatformFamily`, `VERSION_ID`), `/proc/sys/kernel/osrelease`, `/proc/meminfo` (`MemTotal`, `MemAvailable`).
  - **macOS:** only the absolute system binaries `/usr/sbin/sysctl -n` (`kern.osproductversion` — falling back to `/usr/bin/sw_vers -productVersion` — `kern.osrelease`, `hw.memsize`, `kern.hostname`) and `/usr/bin/vm_stat` (`(free + inactive) * page size`); nothing is resolved through `PATH` (`os_info::tests::system_binaries_are_absolute_paths`, mutation `node_os_info_absolute_sysctl_path`).
  - **Windows / other targets:** `os` (Go `GOOS` spelling) and `numCPU` are reported; the other static fields are empty and memory is `0` (gopsutil's failure values, which Go's `OsInfo` also returns on error). No subprocess or FFI is used there.
  - **Cost model:** the static facts (including `numCPU`) are queried **once per process** (`OnceLock`; async callers run the one-time query on `spawn_blocking`). `memoryFree` is the only dynamic field: it is served from a **`1 s`-TTL single-flight cache** (`SampleCache`: an async mutex; the first caller after expiry hands the guard to a **detached** refresh task — `tokio::spawn` wrapping `spawn_blocking` — that stores the sample itself, so a caller cancelled mid-refresh never loses the sample or triggers a second refresh in the window; concurrent callers wait for and reuse that sample — `os_info::tests::sample_cache_is_single_flight_and_ttl_bounded`, `os_info::tests::cancelled_callers_never_lose_the_sample_or_refresh_twice`, mutation `node_os_info_memory_free_ttl_single_flight`). `stats.osInfo` is a `method_async` RPC, so a 1,000-item batch performs at most one blocking query per second (`rpc::api_tests::test_stats_os_info_batch_shares_cached_samples`) and **never runs a subprocess or file read on a Tokio worker** (`os_info::tests::samplers_never_run_on_a_tokio_worker_thread`: on a `current_thread` runtime both the `memoryFree` sampler and the `host_info_async` query must run on a thread other than the single worker). A Linux host whose `/etc/os-release` omits `VERSION_ID` (Arch Linux) reports an empty `platformVersion`, like gopsutil. `numGoroutine` reports the live Tokio task count (`RuntimeMetrics::num_alive_tasks`).
- **RFC 8439 `ChaCha20-Poly1305` AEAD (`zenon-p2p/src/modern/chacha20poly1305.rs`, `~160` LOC for P2P-A `/noise`):** 20-round `[u32; 16]` ChaCha20 block function (`counter = 0` derives one-time Poly1305 `(r, s)` key with `r &= 0x0ffffffc0ffffffc0ffffffc0fffffff`; `counter >= 1` XOR-streams payload), 5x26-bit limb `GF(2^130 - 5)` Poly1305 MAC over `pad16(aad) || pad16(ciphertext) || le_u64(aad.len()) || le_u64(ct.len())`, constant-time 16-byte tag verification (`0` secret-dependent branches), and `Zeroize` on key schedules (`0` extra crates). **Mandatory Verification:** MUST pass the full **RFC 8439 test vectors AND Project Wycheproof `chacha20_poly1305_test.json` vectors** (truncated tags, modified AAD/CT/nonce, edge counter values, empty plaintext/AAD) before Phase 6 sign-off!

---

## 4. Pillar 2 — First-Principles Storage Architecture (`zenon-store`, `FlatOverlay`, `HotStateCache`, `BatchCommitter` & Stage-5 Flusher)

### 4.1 Ground-Truth Workload Analysis Across All Five Stores

Inspecting `crates/zenon-common/src/db/{leveldb,versioned_db,patch,enable_delete,merged}.rs`, `crates/zenon-chain/src/cache/{store,extractor,storage/db}.rs`, `crates/zenon-consensus/src/storage/db.rs`, and `crates/zenon-p2p/src/{discover/database,libp2p/peerdb}.rs` exposes a fundamental architectural mismatch: `zenon-rs` v1 runs **five general-purpose LSM-trees** for workloads that are overwhelmingly **append-only sequential height logs**, **small bounded in-RAM mutable state**, or **tiny peer tables**:

| # | v1 DB Instance | Physical Key Layout | Actual Write Pattern | Actual Read / Iteration / Rollback Pattern | 15M-Momentum Size |
|---:|---|---|---|---|---|
| **1** | **`nom`** (`LdbManager`) | `0x55 \|\| logical_key` (frontier)<br>`0x66 \|\| be_u64(h)` (`Patch.Dump()`)<br>`0x77 \|\| be_u64(h)` (`RollbackPatch.Dump()`)<br>`0x6d \|\| meta_key` (`genesis-spork-address`) | Single writer (`InsertGuard`).<br>**Measured mainnet census (`h=14,506,513`, `85.56M` keys, `20.89 GiB`):** `0x66` (`9.58 GiB`, `45.85%`) + `0x77` (`3.92 GiB`, `18.75%`) + `0x02` (`3.37 GiB`) = **`80.7%` of DB bytes** -> `HeightLog`. Write-once random-hash indexes = **`28.14M` keys (`49.75%` of frontier**, `1.53 GiB`). `0x04\|\|0x05` (`1.66M` keys, avg val `0.2 B`) is ~98% dead `EnableDeleteDb` tombstones. | Hot point `get`s on mutable account/contract state; forward prefix scans (`new_iterator`) on contract tables; `0x77` read only on `pop()` or historical `MA` (`<=360` heights, cached in L1/L2). | **Hot mutable accounts (`22,319`):** `86,764` keys (**`5.04 MiB`**)<br>**Contract state (`0x03\|\|0x04`):** `878 MiB`<br>**Whole `nom` DB (`h=14.51M`):** `20.89 GiB` uncompressed (`10 GiB` Snappy) |
| **2** | **`cache`** (`CacheDbManager`) | `0x55 \|\| 0x00` (frontier)<br>`0x55 \|\| 0x03,0x00 \|\| addr[20] \|\| be_u64(h)` (fused QSR)<br>`0x55 \|\| 0x03,0x01 \|\| addr[20] \|\| be_u64(h)` (`chainPlasma`)<br>`0x55 \|\| 0x04,0x00 \|\| spork[32] \|\| be_u64(h)`<br>`0x77 \|\| be_u64(h)` (**last `100` heights only!**) | Single writer; `full_delete = true`; empty `[]` value marks `0` balance at `>= h`; `prune_account_cache` deletes expired `< ack_h` entries; `0x77` deletes `h - 100` every step; auto-realigned from `nom` on startup. | **Reverse prefix seek (`last()` + `prev()`)** in `CacheStore::find_value` (`cache/store.rs:48-77`) + forward prefix scan in `find_expired_keys`. | **`< 50–150 MiB`** |
| **3** | **`consensus`** (`ConsensusDb`) | `0x00 \|\| be_u64(period_tick)` (`Point`)<br>`0x01 \|\| be_u64(epoch_tick)` (`Point`)<br>`0x0a \|\| proof_hash[32]` (`ElectionData`) | **1 write per 300s** (`~288/day`) + 1 write/day (`epoch`); point delete on reorg. Fronted by in-RAM LRUs. | Point `get` by `be_u64(tick)` or `hash[32]` on LRU miss. **Zero range iteration!** | **`< 200 MiB`** |
| **4** | **`nodeDB`** (`discover`) | `"version"`, `"n:" \|\| id[64] \|\| ":discover*"` | Low-rate UDPv4 ping/pong timestamps + hourly expiry sweep. | Point `get`/`put` + occasional seed scan. | **`< 5 MiB`** |
| **5** | **`peerDB`** (`libp2p`) | `raw_peer_id -> PeerDbRecord` JSON | Strictly capped at **`PEER_DB_MAX_RECORDS = 2,000`** (`peerdb.rs:28`). | Full load/sweep of `<= 2,000` JSON records. | **`< 500 KiB`** |

---

### 4.2 Eight Concrete Flaws With `fjall` in `zenon-rs` v1

1. **CRITICAL `SIGKILL` Crash-Durability Bug (`PersistMode::Buffer`):** Both `LdbManager::add` (`versioned_db.rs:940`) and `CacheDbManager::add` (`cache/storage/db.rs:264`) invoke `ldb.write_batch(&batch, false)` -> **`PersistMode::Buffer` (unfsynced)**! Only `put_metadata` uses `PersistMode::SyncAll`. A `SIGKILL` (`kill -9`) or power outage drops committed momentums buffered in user-space/page-cache journals and leaves `nom`, `cache`, and `consensus` at inconsistent frontiers.
2. **10x–30x Compaction Write Amplification on Immutable History:** `0x66` (`Patch.Dump()`), `0x77` (`RollbackPatch.Dump()`), and `0x55||0x02||be_u64(h)` (`MomentumProto`) are sequential height-indexed logs that are never updated in place — yet `fjall` writes them to its WAL, inserts them into a `crossbeam-skiplist` memtable, flushes L0 SSTables, and perpetually decompresses, merges, and rewrites gigabytes of immutable history across L1 -> L2 -> L3 -> L4.
3. **275-LOC `FjallIterator` Chunked Re-Seek Workaround (`leveldb.rs:514-788`):** Because `fjall`'s range iterator borrows `&Snapshot` and lacks a self-contained `Send` cursor supporting stateful SOI/EOI direction reversals, `FjallIterator` clones `(k.to_vec(), v.to_vec())` into a chunk `Vec`, drops the iterator, and **re-seeks the entire LSM tree from scratch (`Bound::Excluded(last_key)`) every `4 -> 16 -> 64 -> 256` keys**.
4. **`SnapshotRevoker` Global Mutex `O(N)` Contention (`leveldb.rs:123-145, 486-488`):** Every `FjallDb::snapshot()` locks `SnapshotRevoker(Mutex<Vec<Weak<...>>>)` to run an `O(live_snapshots)` `retain` sweep, and every `FjallSnapshot::get()` acquires a `RwLock` read guard on `SnapshotCell`.
5. **65,535-Byte (`u16::MAX`) Key Panic / Journal Hazard (`leveldb.rs:34-58`):** `fjall`/`lsm-tree` encodes internal key lengths as `u16`, failing or corrupting WAL playback on empty or `> 65,535`-byte keys.
6. **5 Concurrent LSM Engines (~10 Compaction Threads + `448 MiB` Unshared Caches):** Opening 5 separate `FjallDb` instances spawns background compaction worker pools and separate WAL journals even for a `< 500 KiB` `peerDB` and `< 5 MiB` `nodeDB`, while fragmenting `256 + 64 + 64 + 32 + 32 = 448 MiB` of `quick_cache` capacity plus rotating `64 MiB` skiplist memtables.
7. **25,000+ LOC of Upstream `lsm-tree` Watermark GC Complexity (`66` Crates):** As documented in `PORTING.md` §2.2, `fjall 2.11.2` (`lsm-tree 2.10.4`) suffered a silent data-resurrection bug in last-level compaction (`worker.rs:329` dropping tombstones above active snapshot watermarks). `fjall 3` still pulls `66` crates (`lsm-tree`, `sfa`, `dashmap`, `flume`, `spin`, `crossbeam-skiplist`, `crossbeam-epoch`, `lz4_flex`, `quick_cache`, `self_cell`, `xxhash-rust`, `enum_dispatch`, `interval-heap`, `varint-rs`, `byteview`, `hashbrown` x2, and `tempfile` in production!).
8. **Zero Consensus Coupling to LSM Internals:** `AccountBlock.ChangesHash` and `Momentum.ChangesHash` are `SHA3_256(Patch::dump())` computed purely in RAM (`patch.rs:207-241`). No consensus rule depends on LSM SSTables.

---

### 4.3 Split-Workload Physical Storage Specification (`crates/zenon-store`)

`zenon-rs` v2 replaces all 5 `FjallDb` instances with **`crates/zenon-store`** (`L1`, depending **only** on `zenon-common`), matching each physical data structure directly to its access pattern:

```mermaid
flowchart TD
    subgraph Callers["Upper Layers (L2 - L8)"]
        P2P["zenon-p2p (nodeDB & peerDB)"]
        Chain["zenon-chain (MomentumPool & ChainCache)"]
        Cons["zenon-consensus (Points & Elections)"]
    end

    subgraph MemLayer["In-Memory Execution & MVCC Layer (zenon-store)"]
        FO["FlatOverlay (Zero-Lock Arena + UndoEntry Stack)"]
        HSC["HotStateCache (256 Shards, committed_tx_id Matched, Pos/Neg Hits)"]
        BC["Stage 4 -> Stage 5 Double-Buffered Flusher (B_staging + B_frozen, 64 MiB Cap)"]
        AV["AtomicView of FrontierView (Zero-Unsafe 16-Slot RwLock<Arc<T>>)"]
    end

    subgraph DiskLayer["Physical Disk Engines (zenon-store)"]
        SNAP["AtomicSnapFile (~120 LOC, 0 Crates: .tmp -> fsync -> rename)"]
        HLOG["HeightLog (~350 LOC, 0 Crates: 256 MiB Segments + 16B/h Index, 1.0x Amp)"]
        BTREE["Unified 5-Table CoW B+Tree State DB (D1=S-B: redb 5.0, 1 Crate, 0 Compaction Threads)"]
    end

    P2P --> SNAP
    Chain --> FO
    FO --> HSC
    HSC --> AV
    Chain --> BC
    Cons --> BC
    BC -->|"Sequential Append (0x66, 0x77, 0x02) + fdatasync"| HLOG
    BC -->|"1 Atomic CoW Tx (nom_state + chain_cache + consensus_store) + fdatasync"| BTREE
    AV --> HLOG
    AV --> BTREE
```

#### 4.3.1 Component 1: `HeightLog` — Zero-Compaction Indexed Segment Store (`crates/zenon-store/src/height_log.rs`, `~350` LOC, `0` Crates)

Physically stores all height-indexed history (`0x66 || be_u64(h)` forward `Patch.Dump()`, `0x77 || be_u64(h)` inverse `RollbackPatch.Dump()`, and `[0x02] || be_u64(h)` serialized `MomentumProto`):

- **On-Disk Files (`<DataDir>/nom/history/`):**
  - `heights.idx`: Dense fixed-stride array of 16-byte little-endian records indexed directly at byte offset `(height - 1) * 16`:
    ```rust
    #[repr(C)]
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    pub struct HeightIndexEntry {
        pub seg_id: u16,     // Segment file number (0..=65535 -> up to 16 TiB at 256 MiB/seg)
        pub flags: u16,      // Bit 0: present; Bits 1..15: reserved (0)
        pub offset: u32,     // Byte offset within seg_<seg_id>.dat (0..268_435_456)
        pub total_len: u32,  // Total record byte length
        pub crc32c: u32,     // Castagnoli CRC-32C over record header + payload bytes
    }
    ```
  - `seg_000000.dat`, `seg_000001.dat`, ...: Append-only segment files rolling at `256 MiB` (`268_435_456` bytes). Each record at `(seg_id, offset)` has exact layout:
    `[u32_le(height_lo) || u32_le(mom_len) || u32_le(patch_len) || u32_le(rb_len) || mom_proto[mom_len] || patch_dump[patch_len] || rb_dump[rb_len]]`.
- **Transparent `[0x02] || be_u64(h)` Routing Parity (`versioned_db.rs:897-920`):**
  - During `BatchCommitter` staging, `set_frontier` keys (`[0x00]`, `[0x01]||hash`, `[0x02]||be_u64(h)`) are still appended to `patch_dump` and `rb_dump` so `get_changes(h)` and `patch_db.json` golden vectors remain byte-identical.
  - Physically, `[0x00]` and `[0x01]||hash[32]` live in the `nom_state` B+Tree, while `[0x02]||be_u64(h)` (`MomentumProto`) is served directly from `HeightLog` (`h <= view.frontier.height`) via `pread` (`FileExt::read_exact_at` on Unix / `FileExt::seek_read` on Windows) with **zero mutexes, `1.0x` write amplification, and zero B+Tree page splits**.
- **`O(1)` Reorg Truncation & Crash-Safe `pop()` Ordering:**
  - **MANDATORY `pop()` Commit-Before-Truncate Order:** On rollback `pop()` (after the Stage-5 drain barrier), the `redb` rollback `WriteTransaction` (`Durability::Immediate` `fdatasync`, restoring `NomState`/`ChainCache`/`Consensus` to `target_height` and bumping `commit_tx_id`) **MUST commit BEFORE `HeightLog::pop_above(target_height)` truncates segments!** That guarantees a crash mid-`pop()` leaves `HeightLog` intact with all rollback patches above `target_height` if `redb` has not yet committed, and cleanly truncates any trailing segments on restart via `HeightLog::reconcile_to(btree_frontier_height)` if `redb` already committed!
  - `pop_above(target_height: u64)` truncates `heights.idx` to `target_height * 16` via `File::set_len`, truncates the active `seg_<N>.dat` to the end of `target_height`'s record, unlinks any empty trailing segment files, and calls `fdatasync`.
  - On startup, **the CoW B+Tree's committed `frontier.height` is the single source of truth**: `HeightLog::reconcile_to(btree_frontier_height)` automatically truncates any uncommitted tail bytes left in `seg_*.dat` or `heights.idx` by an interrupted batch commit OR an interrupted `pop()` after `redb` committed.

#### 4.3.2 Component 2: `AtomicSnapFile` (`crates/zenon-store/src/snap_file.rs`, `~120` LOC, `0` Crates)

Replaces the `nodeDB` and `peerDB` `FjallDb` instances in `zenon-p2p`:
- Binary envelope: `[b"ZSNP" (4B) || version: u32_le || payload_len: u32_le || sha3_256: [u8; 32] || payload]`.
- `PeerDb` (`<= 2,000` records, protecting `>= 24h` tenured peers) and `NodeDb` keep all records in an in-RAM `HashMap` (microsecond reads, zero blocking disk I/O on Tokio tasks!) and flush dirty snapshots via `write(".tmp", 0600) -> sync_all() -> rename() -> dir.sync_all()` every `30s` (if dirty) and unconditionally on `stop()`.

#### 4.3.3 Component 3: Unified 5-Table CoW B+Tree State Engine (`StateBackend` — Accepted `D1 = S-B`: `RedbEngine` + Phase 1 Tip-Scale Exit Gate)

Consolidating `nom_state`, `nom_meta` (`0x6d` `genesis-spork-address` + monotonic `commit_tx_id: u64`), `chain_cache` (live `0x03`/`0x04` height-keyed entries + 100-height `cache_rb` ring), and `consensus_store` (`0x00`, `0x01`, `0x0a`) into **five isolated tables inside ONE `redb 5.0.1` CoW B+Tree database** (`<DataDir>/state.db`) eliminates multi-DB non-atomic commits: a coalesced batch commit updates `nom_state`, `nom_meta`, `chain_cache`, `chain_cache_rb`, and `consensus_store` in **one atomic dual-superblock transaction** (`0` cross-DB frontier skew on `SIGKILL`!).

```rust
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TableId {
    NomState = 0,       // Logical nom frontier keys (native delete, no 0x55 or [0x00] prefix!)
    NomMeta = 1,        // Node-local metadata (e.g. b"genesis-spork-address", b"commit-tx-id")
    ChainCache = 2,     // Derived fused/plasma/spork cache (1-byte PreserveEmptyValues tag!)
    ChainCacheRb = 3,   // Last 100 height rollback dumps for ChainCache
    Consensus = 4,      // 0x00||be_u64(period), 0x01||be_u64(epoch), 0x0a||hash[32]
}

pub trait StateSnapshot: Send + Sync + 'static {
    /// Monotonic transaction ID read from `NomMeta[b"commit-tx-id"]` inside this snapshot!
    /// (NEVER uses momentum height because reorgs revisit heights.)
    fn commit_tx_id(&self) -> u64;
    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<SmallBytes>, StoreError>;
    fn range<'a>(&'a self, table: TableId, start: &[u8], end: &[u8]) -> Result<BTreeCursor<'a>, StoreError>;
}
```

- **Primary Implementation — `RedbEngine` (`crates/zenon-store/src/engine/redb_engine.rs`, `~220` LOC, `1` External Crate `redb = "5"`, Accepted `D1 = S-B`):**
  - Opens `redb::Builder::new().set_cache_size(cfg.redb_cache_bytes).create(path)` (`0` `unsafe` `mmap`, `0` background compaction threads; cache split between `HotStateCache` and `redb` calibrated by the Phase 1 exit gate below) with 5 `TableDefinition<&[u8], &[u8]>` matching `TableId`.
  - **Monotonic `commit_tx_id` Persistence (`C1`):** `redb 5.0.1` exposes **no public `tx_id()` on `ReadTransaction`**. Therefore every `redb` write transaction (both coalesced commits AND `pop()` reorg commits!) increments and persists a strictly monotonic `u64` counter at `NomMeta[b"commit-tx-id"]` (`u64::to_be_bytes()`), and every opened `ReadTransaction` snapshot reads `NomMeta[b"commit-tx-id"]` once at construction to populate `StateSnapshot::commit_tx_id()`. **NEVER** use momentum height as a cache version because reorgs revisit heights!
  - `StateSnapshot` wraps `redb::ReadTransaction` (`Send + Sync`, zero reader mutexes). `BTreeCursor<'a>` wraps `ReadOnlyTable::range_owned()` (`OwnedRange: DoubleEndedIterator`) supporting native `next()` / `next_back()` with **zero chunked re-seeks** and arbitrary key sizes (eliminating `fjall`'s `u16` key panic and 275-LOC `FjallIterator` workaround).
  - `commit_batch` opens one `WriteTransaction`, sets `Durability::Immediate` (`fdatasync` dual-slot CoW commit), applies sorted table mutations across all 5 tables + bumps `NomMeta[b"commit-tx-id"]`, and commits atomically.
- **Mandatory Phase 1 Tip-Scale Exit Gate (`B4 + C5`):**
  - **Measured Mainnet Workload (`docs/BASELINE_MANIFEST.md` §3, `h = 14,506,513`):** While `0x66` + `0x77` + `0x02` (`80.7%` of all `20.89 GiB` uncompressed DB bytes) move cleanly to `HeightLog` and true hot mutable account state (`22,319` accounts) is only **`86,764` keys (`5.04 MiB`)**, write-once random-hash indexes (`0x01`, `0x05`, `0x09`, `0x03||0x01`, `0x03||0x06`, `0x04||0x04`, `0x04||0x06`) account for **`28,136,765` keys (`49.75%` of ALL frontier keys, `1.53 GiB`)**, alongside `3,291,991` `[0x03||0x02]` account block bodies (`1.45 GiB`). Inserting uniformly random 32B hashes into a `28M+`-key CoW B+Tree dirties ~1 leaf page per key per commit if unmitigated.
  - **Empirical Gate Before Phase 2 — PASSED IN COMMIT P1c (`docs/BASELINE_MANIFEST.md` §6, `crates/zenon-store/examples/tip_scale_gate.rs`):** Replayed all `20,000` real mainnet `0x66` `Patch.Dump()` records from `kv_trace_alphanet.bin` against real `VersionedStore` across `0`, `1M`, `10M`, and full mainnet tip (`40,423,460` live `NomState` keys) at locked production defaults (`batch = 4096` and `1024`, `max_age = 250 ms`, `Hot = 512 MiB`, `Redb = 256 MiB`, `64 MiB` hard cap):
    1. **Historical P1b Diagnosis (`full_redb` FAILED -> Split to `WriteOnceStore`):** Keeping all `40.42M` keys in `redb` (`full_redb`, `4.52 GiB` `state.db`) failed the `>= 15,000 mom/s` Tier 2a floor (**`3,404 mom/s` median** `[3.38k..3.42k]`; `WA_log = 44.85x`, `WA_dsk = 71.98x`; `~1.3x–1.5x` deficit from Stage-5 CoW leaf splits alone, compounded to `~3x–5x` by cold Stage-4 rollback-probe misses across `48.5K` brand-new random hashes). Mock upper-bound A/B trials (`split_hash`: `16.4k–21.3k mom/s`; `split_hash+blks`: `72,183 mom/s`) established that partitioning both the 7 write-once random-hash prefixes (`28.14M` keys) AND `0x03||addr||0x02` account block bodies (`3.29M` keys) out of `redb` shrank `state.db` `4.1x` (`4.52 GiB -> 1.07 GiB`, `8.99M` mutable/contract keys).
    2. **Commit P1c Verdict — REAL Integrated `VersionedStore` + Bounded `WriteOnceStore` PASSED (`docs/BASELINE_MANIFEST.md` §6.6):** Implemented crash-safe, reorg-safe **`WriteOnceStore`** (`crates/zenon-store/src/write_once.rs`: immutable CRC-32C 4 KiB sorted runs + **`14`-bit/key `k = 10` Bloom filters** + sparse block index + **bounded universal size-tiered compaction with hard cap `WRITE_ONCE_MAX_RUNS = 12`** + single-pass zero-rescan merge Bloom construction + non-unlink commit-then-error durability, persisted atomically via `NomMeta[WO_MANIFEST_META_KEY]` in `RedbEngine::commit_batch`!) and re-ran `tip_scale_gate.rs` at full `40.42M`-key tip scale across **BOTH** worst-case 12-run layouts (strict per-column 3-repeat medians):
       - **Layout A (`tiered12` quiescent `MAX_RUNS = 12`, `60,000` momentums @ locked `batch = 4096`, `max_age = 250 ms`):** **`35,107.6 mom/s` median** (`[34.9k..35.4k]`, **`2.34x` above the `15,000 mom/s` Tier 2a floor**, **`10.31x` faster than `full_redb`**, **`79.4k mom/s`** on tip-era blocks) **while executing `6` live universal compactions (`2.50M` entries merged, incl. `MAX_RUNS = 12` cap merge + 3-level `T4->T7` cascade)**, strictly keeping `run_count <= 12` at every commit, `WA_log = 6.53x` / `WA_dsk = 7.20x` (incl. all compaction writes), `c_p50/p99 = 11.04 / 25.08 ms`, **`92.02 MiB`** `WriteOnceStore` RAM (`52.73 MiB` Bloom + `39.29 MiB` sparse index), and **`228.1 MiB`** N25 fresh-process isolated `CurRSS` (`275.6 MiB` `ProcPeakRSS`).
       - **Layout B (`equal12` pessimistic `12 × 2.62M` equal cold `T7` runs):** Pre-replay `200,000` cold-NVMe `FrontierView::get` lookups (`1,300.09 MiB` `DiskR`) verified `100%` accurate at **`14,935 pos/s` (`p50/p95/p99 = 83.8 / 109.0 / 122.2 µs`)** and **`640,101 neg/s` (`p50 = 583 ns`, `15.34 MiB` `DiskR`)** with exact empirical **`0.120%`/run (`1.434%` 12-run)** 14-bit Bloom FP rate (matching theoretical `0.119%`/`1.419%`); Commit #1's one-time full-DB `31.43M`-key (`3.29 GiB`) 12-way `T7 -> T8` collapse completes in `~18.5 s` (`406.9 MiB` isolated peak RSS, `198.1 MiB` steady `CurRSS`, `~1.3 µs/mom` amortized over `14.5M` momentums), followed by **`69,478.5 mom/s`** tip replay!
       - **Mandatory `200,000` Real Point-Lookup Workload (`FrontierView::get` over `31.43M–31.60M` keys):** `100,000 / 100,000` cold-NVMe positive hits (`14,845–15,863 /s`, `p50 = 82.8–84.6 µs`), `100,000 / 100,000` negative misses (`640k–2.06M /s`, `p50 = 250–583 ns`), `2,000 / 2,000` recent trace keys verified, and **`0.119%–0.121%`/run** empirical 14-bit Bloom FP across all layouts! **Phase 1 Tip-Scale Exit Gate is CLEARED for Phase 2.**
    3. **Locked Production Defaults (`crates/zenon-store/src/batch_committer.rs`):** `DEFAULT_FLUSH_MAX_COUNT = 4096` (bounded by `64 MiB` `DEFAULT_FLUSH_MAX_STAGED_BYTES`; `batch = 256` was `F_FULLFSYNC`-capped below the `15k` floor — `12.5k mom/s` on an empty P1b DB and `10,089 mom/s` clean / `7,204 mom/s` tip on real P1c `WriteOnceStore`), `DEFAULT_FLUSH_MAX_AGE = 250 ms` (`50 ms` prematurely chopped IBD batches, while `250 ms` avoids premature flushes on `0_clean`/`1M`/`10M`/tip workloads and live-tip single-momentum commits stay at `~20 ms` `fdatasync` latency on macOS NVMe via `flush_if_idle()`, with N33 cap-bound live-tip small-flush WA of `~0.25–2 MiB` per 10s momentum), `DEFAULT_HOT_CACHE_BYTES = 512 MiB` on `StoreConfig::default()` (with `StoreConfig::for_system_ram(total_ram_bytes)` computing `min(512 MiB, RAM / 16)` via `default_budget_for_ram` for constrained hosts; `RepHit = 7.9%–68.0%` during P1c replay, post-replay `HotHit = 100.0%` at `73–90 ns/get`), and `DEFAULT_REDB_CACHE_BYTES = 256 MiB` (`198.1–263.9 MiB` N25 isolated `CurRSS` at full tip scale).
- *Contingency Reference — Non-Selected Option S-A (`CowBTree`, `0` External Crates):* Because `RedbEngine` is encapsulated strictly behind `zenon_store::engine::StateBackend`, a hand-rolled 4 KiB page-slotted CoW B+Tree (`meta_a`/`meta_b` alternating superblocks with `SHA3-256` checksums, chained overflow pages `> 1,024B`, 2-`fdatasync` page-then-root commit, and `[PageFrame; 8]` bidirectional cursor, `~1,450` LOC) remains a drop-in module-local contingency if upstream `redb` ever diverges from project requirements, with zero impact on callers outside `crates/zenon-store/src/engine/`.

#### 4.3.4 Physical Delete Rules: Native `NomState` Deletes vs. `ChainCache` 1-Byte Empty-Value Tag

| Table | `Patch::Put(k, v)` Physical Action | `Patch::Delete(k)` / `Pop` Physical Action | Why Consensus Parity Is 100% Preserved |
|---|---|---|---|
| **`NomState`** | `btree.insert(k, v)` *(raw `v` without `[0x00]` prefix!)* | **`btree.remove(k)` (Native physical delete!)** | Expired HTLCs/PTLCs, cancelled fusions, claimed rewards, and popped `[0x05]` mailbox sends physically vanish from B+Tree leaves instead of leaking `[]` tombstones forever. `ChangesHash` is computed from `FlatOverlay` in RAM before physical commit, and `HeightLog` stores exact `rb_patch` for rollbacks. |
| **`ChainCache`** (`0x03`/`0x04`) | `btree.insert(k, [0x01] \|\| v)` *(note: when `CacheExtractor::delete` writes `v = &[]` at height `h`, stores **1-byte `[0x01]`**!)* | **`btree.remove(k)`** *(used by `pop()` rollback & `prune_account_cache`)* | Distinguishes **`Ok(Some(&[]))`** (a 1-byte `[0x01]` record meaning fused QSR / `chainPlasma` dropped to `0` at height `h`, shadowing heights `< h` in `find_value`) from **`Ok(None)`** (`NotFound`, key physically absent/pruned)! |

---

### 4.4 In-Memory Execution & Double-Buffered Commit Pipeline (`FlatOverlay`, `HotStateCache`, `BatchCommitter` & Stage-5 Flusher)

#### 4.4.1 Lock-Free Single-Owner `FlatOverlay` (`crates/zenon-store/src/overlay.rs`, `~380` LOC)

Replaces `MemDb(RwLock<BTreeMap>)`, `MergedDb`, `EnableDeleteDb`, `SkipDeletedDb`, `SubDb`, and `DisableNotFoundDb`:

```rust
pub enum StateView<'base> {
    Frontier(&'base FrontierView),           // Live committed tip (HotStateCache[T] -> StateSnapshot[T] + HeightLog)
    Staged(&'base StagedBatchView<'base>),   // Stage-4 view: B_staging -> B_frozen -> HotStateCache -> durable StateSnapshot!
    Historical(&'base HistoricalView),       // Lock-free reconstructed ancestor view (MA / historical RPC)
}

pub enum ValueSpan {
    Live { off: u32, len: u32 },             // Present payload in arena[off..off+len] (len == 0 is live empty!)
    Deleted,                                 // Explicit overlay.delete(k) tombstone (emits 0x00 in Patch::dump!)
}

pub struct FlatOverlay<'base> {
    base: StateView<'base>,
    arena: Vec<u8>,                          // Pooled contiguous key/value byte slab (reset with clear(), 0 reallocs)
    index: OpenIndex,                        // Open-addressed hash table (per-process randomized WyHash64, §3.3.9 C6)
    entries: Vec<OverlayEntry>,              // { key_off: u32, key_len: u32, val: Option<ValueSpan> /* None = untouched! */ }
    undo_log: Vec<UndoEntry>,                // { entry_idx: u32, prev_val: Option<ValueSpan> }
    saved_cp: Option<usize>,                 // Cleared to None by BOTH reset() and done()!
    sorted_dirty: bool,                      // Invalidated on put/delete; lazily sorted ONLY if prefix_iter() is called
    sorted_indices: Vec<u32>,
}
```

- **Zero-Alloc `[u8; 128]` Stack Key Assembly (`AccountKeyBuf`):** All `AccountStore` (`[0x03] || addr[20] || sub`), `Mailbox` (`[0x04] || addr[20] || sub`), and embedded contract keys (`<= 96` bytes for 99.99% of keys; `SmallVec` fallback if `> 128` bytes) format directly into a stack `[u8; 128]` buffer, eliminating all `SubDb::join_bytes` heap allocations.
- **`O(1)` `save()` / `O(Δ)` `reset()` / `done()` & Untouched-vs-Tombstone Exactness:**
  - `save()` records `self.saved_cp = Some(self.undo_log.len())`. Every `put`/`delete` pushes `UndoEntry { entry_idx, prev_val }` onto `undo_log`, and `reset()` replays `undo_log` **in reverse order** back to `saved_cp`.
  - **Both `reset()` AND `done()` clear `self.saved_cp = None`** (`if saved_cp.is_none()`, `reset()` is a strict no-op, preserving `vm/vm.go:459-461,487` and `TestReset_TwiceKeepsTheRestoredStore`).
  - **`get()` Fall-Through Invariant:** When `FlatOverlay::get(k)` hits an existing slot in `index` whose `entries[idx].val == None` (an entry rolled back by `reset()` that remains indexed in `OpenIndex`), it **MUST fall through to `self.base.get(k)`** — NEVER treat `None` as `NotFound`!
  - **CRITICAL `ChangesHash` Rollback Rule:** `OverlayEntry.val` is `Option<ValueSpan>` where `None` means *untouched in this overlay*. If key `k` was `None` before `save()`, mutated after `save()`, and rolled back via `reset()`, `entries[entry_idx].val` reverts to **`None` (completely omitted from `into_sorted_patch` and `prefix_iter`)** — NEVER `Some(ValueSpan::Deleted)`! Conversely, an explicit `overlay.delete(k)` outside a rolled-back checkpoint sets `Some(ValueSpan::Deleted)` and **unconditionally emits `0x00 || uvarint(|k|) || k` in `into_sorted_patch()` even when `k` was absent in `base`**, preserving 100% parity with `EnableDeleteDb(full_delete=false)` + `MemDb::changes()` (verified against `testdata/vectors/patch_db.json:375-426`).
- **Exact Streaming `ChangesHash` Generation:** `into_sorted_patch(&mut self)` (or zero-alloc streaming hasher for Stage 4b) filters `entries` where `val.is_some()`, sorts them by `arena[key_off..key_off+key_len]` in ascending lexicographical byte order, and emits exact `goleveldb.Batch.Dump()` bytes (`0x01 || uvarint(|k|) || k || uvarint(|v|) || v` for `Some(Live)`, `0x00 || uvarint(|k|) || k` for `Some(Deleted)`).
- **Lazy Merged Prefix Iteration:** 99% of blocks perform only point `get`/`put`/`delete` and never sort `entries`. When a contract calls `prefix_iter(prefix)`, `FlatOverlay` sorts `sorted_indices` (entries with `val.is_some()`) once if `sorted_dirty` and runs a 2-way merge iterator between `sorted_indices` and `base.range(prefix_start, prefix_end)` (suppressing `Some(ValueSpan::Deleted)` keys while passing `None` untouched keys transparently from `base`).
- **Lock-Free `HistoricalView` (`crates/zenon-store/src/historical.rs`, `~190` LOC):** Reconstructs any ancestor state `h_target <= frontier_height` **without holding any global store lock across disk I/O**:
  - If `h_target` lies inside `B_staging` or in-flight `B_frozen`, folds in-RAM `rb_patch`es down to `h_target` over `StagedBatchView`.
  - For committed heights, probes a sharded lock-free rollback cache (`L1 = 400` recent height delta maps covering the full `360`-momentum `maximumCacheHeightDifference` / `maxPeerEmbeddedAckGap` hot tier + `L2 = 16` folded overlays capped at `32 MiB`, purged on `pop()` before `FrontierView` publish), or reads `rb_dump` slices from `HeightLog` via lock-free `pread` and folds them over the pinned `FrontierView` `StateSnapshot`.

#### 4.4.2 256-Shard `HotStateCache` — Exact `commit_tx_id` & Single-Writer Contract (`crates/zenon-store/src/hot_cache.rs`, `~260` LOC — `C1`)

- **Structure:** `[CacheLinePadded<Mutex<LruShard>>; 256]` (total capacity locked by the Phase 1 tip-scale exit gate — candidate default `512 MiB` / `min(512 MiB, RAM / 16)`), keyed by `WyHash64(logical_key)` with **all 4 secret words randomized per process via `getrandom` (§3.3.9 C6)**. Each shard stores `committed_tx_id: u64` at the shard level (**zero per-entry version tags!**).
- **Positive & Negative Caching:** Stores `CachedState::Present(InlineOrArcBytes)` **and** `CachedState::Absent`. Caching `Absent` turns guaranteed-miss probes on newly created block hashes (`0x01`, `0x05`, `0x09`), first-time sender/receiver mailboxes, and `rollback_patch` lookups into `~25 ns` RAM hits instead of B-tree reads.
- **Exact Single-Writer & Coherence Contract (`C1` — 5 Mandatory Rules):**
  1. **Single Writer:** `HotStateCache` mutations are performed **exclusively by the Stage-5 flusher thread on batch commit**, and by **Stage 4 ONLY on `pop()` after a full Stage-5 drain barrier** (when `B_frozen` is empty and no flusher write is in flight).
  2. **All-256-Shard `committed_tx_id` Bump:** On every durable batch commit (from `T -> T + 1`) AND on every `pop()` (replaying `rb_patch` into `HotStateCache` before advancing `T -> T + 1`), the writer acquires each of the **256 shard locks** in ascending shard order (`0..256`), applies any mutations belonging to that shard, and **bumps `shard.committed_tx_id = new_tx_id` across ALL 256 shards — even shards with zero mutated keys!** This eliminates per-entry version tags and guarantees global shard-epoch coherence.
  3. **Stage-3 Prefetcher Fill Rule:** Stage-3 prefetcher threads load their `FrontierView(snap_tx_id)` snapshot and pass `snap_tx_id` on cache fill. Under the target shard lock, a prefetcher fill is **discarded unconditionally unless `snap_tx_id == shard.committed_tx_id`** (preventing a stale prefetcher read from ever overwriting a newer committed value or tombstone!).
  4. **Reader Coherence Rule (`FrontierView(T)`):** Any concurrent reader (RPC, Stage-3 prefetcher, Stage-4 executor base lookup) holding `FrontierView(T)` (where `T = snap.commit_tx_id()`, read from `NomMeta[b"commit-tx-id"]`) **may read a `HotStateCache` shard ONLY when `shard.committed_tx_id == T`**; if `shard.committed_tx_id != T` (e.g. a newer commit or `pop()` is mid-rollout or has already advanced past `T`), the reader **bypasses the cache and reads directly from its pinned `StateSnapshot`** (`0` stale reads, `0` races!).
  5. **Stage-4 Atomic Swap at Momentum Boundary:** When Stage 5 finishes committing `B_frozen` (`fdatasync` -> all 256 `HotStateCache` shards bumped to `T + 1` -> `AtomicView<FrontierView>` swapped to `T + 1`), Stage 4 **drops `B_frozen` and swaps its base `StateSnapshot` to `FrontierView(T + 1)` in ONE atomic step at a momentum boundary** (between `h_i` and `h_{i+1}`), so `StagedBatchView` never observes a gap or double-applied state.

#### 4.4.3 Double-Buffered `BatchCommitter` & Stage-5 FIFO Flusher (`crates/zenon-store/src/batch_committer.rs`, `~480` LOC — `B3 + C1`)

Decouples disk `fdatasync` completely from Stage 4's serial execution thread while preserving single-writer determinism, zero lost commits on `SIGKILL`, and exact read visibility across all stores:

1. **Double-Buffered Staging Architecture (`B_staging` + `B_frozen`):**
   - **Single FIFO Flusher Thread (Stage 5):** Owns all disk writes (`HeightLog` + `redb` `WriteTransaction`). At most **1 frozen batch (`B_frozen`)** is in flight in Stage 5 while Stage 4 actively builds **1 staging batch (`B_staging`)**. If Stage 4 hits a batch-close trigger while `B_frozen` is still flushing, Stage 4 blocks cleanly on the 1-slot handoff channel until Stage 5 finishes `B_frozen` (natural backpressure, bounded RAM!).
   - **Exact Stage-4 Read Order (`StagedBatchView`):**
     **`FlatOverlay -> B_staging -> B_frozen -> HotStateCache (only if shard.committed_tx_id == base_snap.commit_tx_id()) -> durable StateSnapshot`**.
   - **Full Store Coverage:** `StagedBatchView` covers **all three domains**:
     1. **`NomState` + Staged `HeightLog` (`[0x02]||h`):** Mutated frontier keys + in-RAM `staged_momentums` for `[0x02]||be_u64(h)` + `0`-miss in-RAM `rb_patch` synthesis (`staged` -> `B_frozen` -> `HotStateCache` -> `base_snap`);
     2. **`ChainCache`:** Derived height-keyed `0x03`/`0x04` patches, bounded `16,384`-entry `last_plasma: LruMap<Address, U256>`, baseline-preserving account prunes, `100`-height `ChainCacheRb` ring, plus in-RAM `SporkIndex` / `TimestampIndex` / `DelegationIndex`;
     3. **`Consensus` / concrete `SealVerifier`:** Staged period/epoch `Point`s and `ElectionData` (`0x00`, `0x01`, `0x0a`).
2. **Unified Batch-Close Triggers (Zero IBD-vs-Tip Mode Switch!):**
   Stage 4 closes `B_staging` and hands it off to Stage 5 whenever **any** of four uniform conditions fires:
   - `count >= max_count` (calibrated empirically in Phase 1 exit gate across `256` / `1024` / `4096`);
   - `staged_bytes >= 64 MiB` (**hard memory cap** bounding `B_staging` + `B_frozen` to `<= 128 MiB` combined);
   - Stage 3->4 input queue is empty (at live tip, single momentums flush immediately with sub-millisecond latency without any IBD/tip heuristic flag!); or
   - `batch_age >= 50 ms` (bounds commit latency under trickle traffic).
3. **Mandatory Stage-5 Drain Barriers:**
   Stage 4 flushes `B_staging` (if non-empty) and waits for Stage 5 to fully drain `B_frozen` before executing any of four barrier events:
   1. **Reorg (`pop()`) below the frozen boundary** (guarantees Stage 4 is the sole writer to `HotStateCache` and `redb` during `pop()`);
   2. **Unknown-spork fail-closed halt** (per-height `spork_index.all_enforced_implemented(h)` commits strictly valid prefix `..=(enforcement_height - 1)` and drains before halting with `ErrUnknownActiveSpork`);
   3. **Graceful `Node::stop()` shutdown**;
   4. **Local Pillar momentum production** (ensures canonical state is durable before signing/broadcasting a Pillar block).
4. **Two-Step Crash-Consistent Stage-5 Flush Order (`B_frozen` Lifetime):**
   - **Step A:** Append all `N` height records of `B_frozen` to `HeightLog` and call `fdatasync` (`seg_*.dat` + `heights.idx`).
   - **Step B:** Apply deduplicated `NomState`, `ChainCache`, `ChainCacheRb`, `Consensus`, and incremented `NomMeta[b"commit-tx-id"] = T + 1` in **one `redb` `WriteTransaction`** with `Durability::Immediate` (`fdatasync` dual-superblock commit).
   - **Step C:** Update `HotStateCache` and bump `committed_tx_id = T + 1` across **all 256 shards** (§4.4.2 Rule 2), open `FrontierView(T + 1)` over the newly committed `ReadTransaction`, and swap `AtomicView<FrontierView>` (16-slot `RwLock<Arc<FrontierView>>`).
   - **Step D:** Signal Stage 4 completion — Stage 4 drops `B_frozen` and swaps its base snapshot to `FrontierView(T + 1)` **only after Step C finishes**, at the next momentum boundary!

---

## 5. Pillar 3 — Refined Acyclic Crate DAG (`L-1`–`L9.5`), 3-Way `ExecError` & Zero-Alloc Core/VM

### 5.1 Upgraded Acyclic Workspace DAG (`15` Production Crates + Dev-Only `zenon-testkit`)

`zenon-rs` v2 upgrades the workspace topology to match `go-zenon-v1`'s clean domain separation while enforcing strict acyclic layering across both `[dependencies]` and `[dev-dependencies]`:
1. Adding **`crates/zenon-testkit` (`L-1`, zero external AND zero internal dependencies, strictly `[dev-dependencies]` only)** so every crate from `zenon-common` up can run deterministic tape-based shrinking property tests without introducing any external test framework crates or DAG cycles.
2. Extracting physical & overlay storage out of `zenon-common::db` into **`crates/zenon-store` (`L1`)** in Phase 1, leaving `zenon-common` (`L0`) pure in-memory types, `Uint<N>`/`Int<N>`/`WireInt`, crypto, `protowire`, **canonical RLP (`zenon-common::rlp`)**, error codes, sync primitives, and `ProtocolParams` (`0` disk or async network dependencies). Moving RLP to `L0` **eliminates the `zenon-p2p -> zenon-abi` edge**!
3. **Eliminating `zenon-pow`/`zenon-vm`/`zenon-genesis` -> `zenon-wallet` coupling warts:** Moving OS CSPRNG (`fill_random_bytes` via `getrandom`), stateless Ed25519 verification (`verify_ed25519`), and public-key-to-address derivation into `zenon-common::crypto` restricts `zenon-wallet` (keystore/Argon2id/AES-GCM) strictly to `zenon-pillar`, `zenon-node`, and `zenon-app`!

```mermaid
flowchart TD
    LM1["L-1: zenon-testkit (dev-only: 0 external deps, 0 internal deps, WyRand + tape shrinking property harness)"]
    L0["L0: zenon-common (types, Uint<N>/Int<N>/WireInt, crypto, protowire, rlp, errors, sync, ChannelLogger, 16-slot AtomicView, ProtocolParams)"]
    L1A["L1: zenon-abi (ABI, constants, 12 embedded definitions)"]
    L1S["L1: zenon-store (HeightLog, redb 5.0.1 CoW B+Tree, AtomicSnapFile, FlatOverlay, HotStateCache, Stage-5 Flusher)"]
    L2N["L2: zenon-nom (AccountBlock, Momentum, DetailedMomentum, iterative Proto/RLP/JSON)"]
    L2W["L2: zenon-wallet (BIP-39, SLIP-0010, Argon2id, AES-256-GCM KeyStore)"]
    L2P["L2: zenon-p2p (DevP2P RLPx/UDPv4, Modern P2P-A /znn/eth/1 + Kad, SwitcherServer)"]
    L3["L3: zenon-pow (CheckPoWNonce, PR #346 Legacy PoW, DynamicPlasma)"]
    L4["L4: zenon-chain (Chain, Pools, ChainCache, SporkIndex, TimestampIndex, DelegationIndex)"]
    L5["L5: zenon-consensus (GoRandV1, Elections, Points, Concrete SealVerifier, FinalityWatermark)"]
    L6["L6: zenon-vm (Ordered Verifier, Typestate VmContext, 3-Way ExecError Supervisor, 12 Contracts)"]
    L7G["L6.5: zenon-genesis (Alphanet Embedded Genesis & Mock Genesis)"]
    L7P["L7: zenon-protocol (eth/61 Handler, Stages 1-5 + 4b Sync Pipeline, 30-Block Reorg, Quarantine)"]
    L8["L8: zenon-pillar (PillarWorker, K-Way Max-Heap ContentSelector)"]
    L9N["L9: zenon-node (Node, Hardened HTTP/WS JSON-RPC 2.0, Subscribe, Deterministic MockNode)"]
    L9A["L9.5: zenon-app (znnd, libznn cdylib, devnet-keygen, plasma-setvars, genesishash)"]

    L0 -.->|dev| LM1
    L1A --> L0
    L1S --> L0
    L2N --> L1A
    L2N --> L0
    L2W --> L0
    L2P --> L1S
    L2P --> L0
    L3 --> L2N
    L3 --> L1A
    L3 --> L0
    L4 --> L3
    L4 --> L2N
    L4 --> L1S
    L4 --> L1A
    L4 --> L0
    L5 --> L4
    L5 --> L2N
    L5 --> L1S
    L5 --> L1A
    L5 --> L0
    L6 --> L5
    L6 --> L4
    L6 --> L3
    L6 --> L2N
    L6 --> L1S
    L6 --> L1A
    L6 --> L0
    L7G --> L6
    L7G --> L4
    L7G --> L2N
    L7G --> L1S
    L7G --> L1A
    L7G --> L0
    L7P --> L6
    L7P --> L5
    L7P --> L4
    L7P --> L2P
    L7P --> L2N
    L7P --> L1S
    L7P --> L1A
    L7P --> L0
    L8 --> L7P
    L8 --> L6
    L8 --> L5
    L8 --> L4
    L8 --> L3
    L8 --> L2W
    L8 --> L2N
    L8 --> L1S
    L8 --> L1A
    L8 --> L0
    L9N --> L8
    L9N --> L7P
    L9N --> L7G
    L9N --> L2P
    L9N --> L2W
    L9A --> L9N
    L9A --> L7G
    L9A --> L2P
    L9A --> L2W
    L9A --> L0
```

*(Note: `L9N` [`zenon-node`] directly depends on all `L0`–`L8` crates in `Cargo.toml`; transitive arrows from `L9N` to `L0`–`L6` and dev-only arrows to `L-1` are elided above strictly for visual legibility. Assigning `zenon-testkit = -1`, `zenon-genesis = 6.5`, and `zenon-app = 9.5` ensures every `[dependencies]` AND `[dev-dependencies]` edge satisfies strict `rank(dep) < rank(crate)` with **zero** special-case exceptions!)*

**CI Acyclic Layer Gate (`scripts/check_dag.py` over `cargo metadata --no-deps`):** Enforces strict `rank(dep) < rank(crate)` across **both `[dependencies]` AND `[dev-dependencies]`** with zero exceptions, verifies `zenon-testkit` has 0 external / 0 internal deps and is never in any crate's normal `[dependencies]`, and verifies dependency budget caps per phase. All cross-layer integration suites requiring `MockNode` or `rpc` remain strictly in `crates/zenon-node/tests/`.

---

### 5.2 3-Way `ExecError`, Retained `Supervisor` `catch_unwind` Boundaries & `docs/DEAL_WITH_ERR_LEDGER.md` (`B1 + C2`)

In `zenon-rs` v1, **`281` `deal_with_err` call sites** (mapped to **`252` core tracked Go `DealWithErr` sites** [`vm`: `221`, `chain`: `29`, `consensus`: `2`, `verifier`: `0`] + **`41` outer Go sites** = **`293` total Go sites** in [`docs/DEAL_WITH_ERR_LEDGER.md`](DEAL_WITH_ERR_LEDGER.md)) panic on storage/invariant/decode errors, relying on 7 `std::panic::catch_unwind` wrappers in `Supervisor` (`supervisor.rs:246..476`) to map panics to `ErrVmRunPanic`! Meanwhile, `zenon-protocol/src/error.rs` (383 LOC) emulates Go's `errors.Is`/`errors.As` via pointer-identity `Sentinel`s and `&dyn Any` downcasting over `Arc<dyn GoError>`.

Simply collapsing all errors into a 2-way `(Revert | FatalStore)` split would silently break Go consensus parity: in `go-zenon`, `ErrVmRunPanic` behaves **distinctly** from BOTH normal `Revert` (does NOT roll back to `saved_cp` to emit a status-2 receive/refund — discards the whole overlay and produces no block!) AND normal consensus rejections (excluded from `rejected_candidates` per `sidechain_rejection.go:128`; from an account-block it quarantines the peer, as go-zenon-v1 does).

**`zenon-rs` v2 Mandatory 3-Way `ExecError` Law (Gated on [`docs/DEAL_WITH_ERR_LEDGER.md`](DEAL_WITH_ERR_LEDGER.md) in Phase 4):**
1. **Strict 3-Way Error Separation:**
   ```rust
   /// Exact 3-way execution outcome preserving 100% parity with go-zenon's RecoverStack /
   /// sidechain_rejection.go:128 semantics while eliminating panic-as-control-flow.
   pub enum ExecError {
       /// 1. Deterministic consensus contract rejection (all 148 verifier/VM/embedded error codes).
       ///    Rolls back `FlatOverlay` to `saved_cp` and emits a status-2 failed ContractReceive / refund!
       Revert(VmError),

       /// 1b. Deterministic non-sentinel contract rejection preserving raw Go error text
       ///     (e.g., Bridge `"network type not supported"` / `"data len is not 32"` / base64 decode,
       ///     Liquidity `SetTokenTuple` ZTS parse, Pillar reward distribution checks). Treated
       ///     identically to `Revert(_)` by `is_revert()` and `Vm::generate_embedded_receive`
       ///     (rolls back `FlatOverlay` to `saved_cp` and emits status-2 `ContractReceive` / refund).
       RevertMsg(String),

       /// 2. VM invariant violation / recovered panic (e.g., `SubBalance` underflow, unexpected
       ///    numeric-bound overflow, or caught defense-in-depth panic inside `Supervisor`).
       ///    WHOLE momentum/block overlay is discarded (NEVER checkpoint reset!), NO block is produced,
       ///    and the candidate is EXCLUDED from `rejected_candidates` (`sidechain_rejection.go:128`).
       VmRunPanic(String),

       /// 3. Fatal local disk I/O, CRC-32C mismatch, or corrupt B+Tree page.
       ///    Aborts batch execution immediately (NEVER commits a status-2 block or corrupt state!).
       FatalStore(StoreError),
   }
   ```
2. **Fallible Storage + Complete `docs/DEAL_WITH_ERR_LEDGER.md` Disposition (Phase 4 Gate):**
   - Every single one of the **252 Go `DealWithErr` sites** is audited in [`docs/DEAL_WITH_ERR_LEDGER.md`](DEAL_WITH_ERR_LEDGER.md) with its exact `Go File:Line`, `Rust File:Line`, calling paths, Go recover boundary, Go outcome, and mandated Rust v2 disposition (`ExecError::VmRunPanic`, `ExecError::FatalStore`, `RpcError`, or background-task error log). Phase 4 cannot land without resolving every row of `docs/DEAL_WITH_ERR_LEDGER.md`.
   - All `zenon-abi::definition::*` storage helpers (`get_*`, `save`, `delete`), `AccountStore` methods, `Mailbox`, and `VmContext` methods return `Result<_, StoreError>` / `Result<_, ExecError>`. `zenon_common::errors::deal_with_err` is deleted in Phase 4.
   - **Numeric-bound overflow law:** Any unexpected intermediate numeric overflow outside `abi::pack`'s explicit mod-`2^256` mask returns **`ExecError::VmRunPanic` / hard error (NEVER `ExecError::Revert`)**.
3. **Retained Defense-in-Depth `catch_unwind` at the 7 `Supervisor` Entry Points (`C2`):**
   - Retain **exactly 1 defense-in-depth `std::panic::catch_unwind` boundary at each of the 7 `Supervisor` entry points** (`supervisor.rs`). Any unexpected panic caught there is logged at `ERROR` level and mapped strictly to **`ExecError::VmRunPanic(msg)` (NEVER `ExecError::Revert`)**, guaranteeing zero silent status-2 fabrication while matching Go's `defer RecoverStack()` safety net if an unanticipated bug panics in production.
4. **Typed `ProtocolError` Enum (Deleting `zenon-protocol/src/error.rs` `GoError`/`Sentinel`):**
   - Replace `Arc<dyn GoError>` + `Sentinel` pointer comparisons with a flat `#[derive(Debug, Clone, Eq, PartialEq)] pub enum ProtocolError` carrying structured variants (`Verifier(VerifierError)`, `Vm(VmError)`, `VmRunPanic(String)`, `UncommittedBody { inner: Box<ProtocolError>, peer_id: PeerId }`, `SideChainRejected(SideChainReason)`, `UnknownActiveSpork(Hash)`, `ImportDeferred { until: Instant }`, `Store(StoreError)`), with deterministic `quarantine_disposition(&self)` and `poisons_candidate_hash(&self) -> bool` methods (`VmRunPanic` returns `false` per `sidechain_rejection.go:128`).

---

### 5.3 Zero-Allocation `ComputeHash`, Immutable `&AccountBlock` Verification & Typestate `VmContext`

#### 1. Fixed Stack-Buffer `ComputeHash` (`0` Heap Allocations)
- **`AccountBlock::compute_hash(&self) -> Hash` (`crates/zenon-nom/src/account_block.rs`):**
  - When `self.amount` is `WireInt::Inline { neg: false, mag }` (100% of canonical blocks), assembles all 16 fields directly into a single **`let mut buf = [0u8; 306];`** stack array:
    `[0..8] version || [8..16] chain_id || [16..24] block_type || [24..56] prev_hash || [56..64] height || [64..104] MA(40B) || [104..124] addr(20B) || [124..144] to_addr(20B) || [144..176] mag.to_bytes32() || [176..186] zts(10B) || [186..218] from_hash || [218..250] desc_hash || [250..282] data_hash || [282..290] fused_plasma || [290..298] difficulty || [298..306] nonce(8B)` -> `sha3_256(&buf)`.
  - `descendant_blocks_hash()` streams `d.hash` (`[u8; 32]`) directly into a stack `Sha3_256` state (`0` `Vec` concat; `0` descendants -> `SHA3_256(b"")` const `EMPTY_SHA3`). `data_hash` uses `EMPTY_SHA3` when `data.is_empty()`.
- **`Momentum::compute_hash(&self) -> Hash` (`crates/zenon-nom/src/momentum.rs`):**
  - Assembles fields into **`let mut buf = [0u8; 176];`**: hashes `buf[..160]` when `self.version < 2`, or `buf[..176]` (appending `be_u64(next_fusion_price)` + `be_u64(next_work_price)`) when `self.version >= 2`.
  - `content.hash()` streams each 60-byte `AccountHeader::to_bytes()` (`addr[20] || be_u64(height) || hash[32]`) **in exact slice order without sorting** into a stack `Sha3_256` hasher (`0` heap allocations).
- **Cached Wire Sizes on `AccountBlock` (Strict Mutation Invalidation):** `AccountBlock` caches `rlp_len: AtomicU32` and `proto_len: AtomicU32` (`0` = uncached, populated on decode or first query) so `AccountPool` and `ContentSelector` check byte budgets in `O(1)` without re-serializing blocks into throwaway `Vec<u8>`s. **Mandatory Invalidation Rule:** EVERY mutator on `AccountBlock` (updating `data`, `hash`, `signature`, `public_key`, `nonce`, `fused_plasma`, `difficulty`, `descendant_blocks`, `changes_hash`, etc., or exposing `&mut` via setter helpers) **MUST reset BOTH `rlp_len` and `proto_len` to `0`** so stale cached wire lengths can never violate `ContentSelector` budgets!

#### 2. Immutable `&AccountBlock` Verification (PR #339 Without `&mut` Mutation or Clones!)
In `zenon-rs` v1, all 84 `EmbeddedMethod::validate_send_block` implementations take `&mut AccountBlock` and overwrite `block.data` with canonically re-packed ABI bytes, forcing `Supervisor::apply_block_with_status` to deep-clone `AccountBlock` beforehand and recompute `block.compute_hash() != pre_hash` afterward.

In `zenon-rs` v2:
- `validate_send_block(&self, block: &AccountBlock, ctx: &SendValidationCtx<'_>) -> Result<CalldataCheck, ExecError>` takes an **immutable `&AccountBlock`** and checks ABI canonical encoding against a stack/reused pack buffer, returning:
  ```rust
  pub enum CalldataCheck {
      Canonical,                        // block.data matches ABI.pack_method(...) byte-for-byte
      NonCanonical(Vec<u8>),            // Unpacked cleanly, but repacked bytes != block.data
  }
  ```
- **External Block Verification (`Supervisor::apply_block` / Stage 4):**
  1. If `DynamicPlasmaSpork` is active at `MA` and `data.len() > 4` and unpack succeeds with `repacked_len != block.data.len()`, `check_no_trailing_bytes` returns `Err(VmError::AbDataTrailingBytes)` *before* `validate_send_block` (preserving exact pre/post-spork error precedence!).
  2. If `validate_send_block` returns `Ok(CalldataCheck::NonCanonical(_))` (either pre-spork trailing bytes OR pre-/post-spork dirty ABI padding of identical length), `Supervisor` deterministically returns **`Err(VerifierError::AbHashInvalid)`** — **100% identical to mutating `block.data` + failing `compute_hash() == pre_hash`, with ZERO mutation of `&AccountBlock` and ZERO `AccountBlock::clone()`!**
- **Local Block Generation (`Supervisor::generate_from_template`):** If `CalldataCheck::NonCanonical(canonical)` is returned on an unsigned local template, writes `template.data = canonical` prior to computing `hash` and signing.

#### 3. Typestate `VmContext` Over Non-Virtual `FlatOverlay`
Replaces the 4-`Option` `AccountVmContextImpl` (`account_context.rs:22-58`) and `Arc<dyn Db>` virtual calls with four zero-cost concrete context structs over `&mut FlatOverlay<'a>`:
- `UserVmCtx<'a>` (user send/receive execution)
- `EmbeddedVmCtx<'a>` (exposes `storage_overlay()`, `pillar_reader()`, `emit_descendant()`, `save()`/`reset()`)
- `PlasmaVmCtx<'a>` (read-only base plasma & fusion check)
- `GenesisVmCtx<'a>` (genesis block synthesis without `Consensus`/`ChainCache`)

Capabilities are enforced at compile time rather than panicking via `.expect("... requires pillar_reader")` at runtime.

---

## 6. Pillar 4 — Multi-Core Sync Pipeline (Stages 1–5 + 4b), O(1) Materialized Indexes & Consensus Boundaries

### 6.1 The Multi-Core Sync Pipeline (`crates/zenon-protocol/src/pipeline/` — Stages 1–5 + Stage 4b)

Replaces the single-peer sequential `Downloader` (`10ms`/`100ms` sleep loops + single-thread `ChainBridge` execution) with a bounded multi-stage pipeline using dedicated OS worker threads (`std::thread`) for CPU, prefetch, off-thread `ChangesHash` verification (Stage 4b), and asynchronous double-buffered disk flushing (Stage 5) so Tokio network reactor tasks and Stage 4's serial execution loop never stall on disk I/O:

```mermaid
flowchart LR
    Peers["Active P2P Peers (Dual Token Buckets)"]
    S1["Stage 1 (Tokio Async): Windowed Fetcher (4 x 512 Headers, 4096-Block Ring)"]
    C12["Bounded Channel (cap = 512 DetailedMomentums)"]
    S2["Stage 2 (NumCPU OS Threads): Stateless Pre-Verifier (Decode, Hash, Ed25519, PoW, Static ABI -> PreverifiedFlags)"]
    C23["Ordered Reassembly Buffer (cap = 512 PreverifiedMomentums)"]
    S3["Stage 3 (8 OS Reader Threads): MVCC Snapshot Prefetcher (Warms 256-Shard HotStateCache @ snap_tx_id)"]
    C34["Coalesced Batch Queue"]
    S4["Stage 4 (Single-Writer L1 InsertGuard): FlatOverlay + Verifier + VM -> B_staging"]
    S4B["Stage 4b (Off-Thread Workers): Streaming ChangesHash Verification (Strict Lower-Height Ordering)"]
    S5["Stage 5 (Single FIFO Flusher Thread): B_frozen -> HeightLog + redb fdatasync -> 256-Shard HotStateCache + FrontierView(T+1)"]

    Peers <--> S1
    S1 --> C12 --> S2 --> C23 --> S3 --> C34 --> S4
    S4 -.->|"Sorted Patch Streams"| S4B
    S4B -.->|"Ordered Verdicts (<= i)"| S4
    S4 -->|"B_staging -> B_frozen (1 In-Flight, <=64 MiB)"| S5
```

#### Stage 1 — Async Multi-Peer Windowed Coordinator (`pipeline/fetcher_stage.rs`)
- Finds common ancestor via binary search, then pipelines **`4 x 512` concurrent header windows** across top RTT/throughput-scored peers into a lock-free/fine-grained `4,096`-slot body assembly ring (`0` sleep-poll loops; event-driven `Notify` wakeups). All peer-keyed maps/rings use `std::collections::hash_map::RandomState` (§3.3.9 C6).
- **Inbound Per-Peer Dual Token Buckets (`request_budget.rs`):** Enforces `8,192 lookups/s` (`32,768` burst, **`8x` cost penalty on DB miss** to defeat random-hash DoS!) and `16 MiB/s` outbound reply bandwidth (`64 MiB` burst) per peer.

#### Stage 2 — Dedicated `NumCPU` Stateless Parallel Pre-Verifier (`pipeline/preverify_stage.rs`)
- Runs on `std::thread::available_parallelism()` OS threads. Decodes wire frames (if raw), computes `Momentum::compute_hash()` and `AccountBlock::compute_hash()` (recursive descendants), runs cofactorless RFC 8032 Ed25519 `VerifyingKey::verify` (**NO `"batch"` feature, NEVER `verify_strict`**) fronted by a **per-thread raw-32B `VerifyingKey` LRU cache (`RandomState`, C6) with negative entries** (RETAINED per B6 after unbiased `docs/BASELINE_MANIFEST.md` measured `18.06 µs` cold vs `16.12 µs` cached = **`+10.7%` > 5%**; enforcing **PR #350**: `pub_key.len() != 32 || sig.len() != 64` -> `SIG_INVALID`, never panic!), secp256k1/BIP-340 checks, non-spork-gated PoW (`difficulty < 1 << 63`), and static ABI unpack/repack checks.
- **MANDATORY Error-Precedence Preservation Contract (`PreverifiedMomentum`):**
  ```rust
  /// Unforgeable crate-private bitfield recording stateless crypto/hash/PoW results.
  /// CRITICAL: Stage 2 NEVER drops or rejects a momentum early! Stage 4 runs contextual checks
  /// in exact go-zenon order and reads these bits ONLY at the exact step where verifier checks
  /// pow(), hash(), or signature() (Bend law: parallel_preverify_matches_serial).
  #[derive(Copy, Clone, Debug)]
  pub(crate) struct BlockPreverifyBits(u16);
  // Bit 0: HASH_COMPUTED_EQ_WIRE
  // Bit 1: ED25519_SIG_VALID
  // Bit 2: POW_UNSIGNED_CHECKED (difficulty < 2^63)
  // Bit 3: POW_UNSIGNED_VALID
  // Bit 4: ABI_STATIC_NO_TRAILING_BYTES
  // Bit 5: ABI_CANONICAL_PADDING_EQ

  pub struct PreverifiedMomentum {
      pub detailed: DetailedMomentum,          // Owned (zero defensive deep-clone in Stage 4!)
      pub source_peer: PeerId,
      pub mom_hash_valid: bool,
      pub mom_sig_valid: bool,                 // False if pub_key.len() != 32 (PR #350 -> ErrMSignatureInvalid)
      pub content_sorted_and_matches_body: bool,
      pub block_bits: Vec<BlockPreverifyBits>, // Indexed in exact traversal order
  }
  ```
- **Anti-Poisoning `UncommittedBodyError` (`is_body_delivery_error == true`):**
  Once `Momentum.compute_hash() == Momentum.hash` and `Momentum.signature` pass, `Content[i]` cryptographically binds `AccountHeader(address[20] || be_u64(height) || block_hash[32])`. Note that if `block.compute_hash() == block.hash == Content[i].hash`, all 16 hashed fields of `block` (including `difficulty`, `nonce`, `data_hash`, `descendant_blocks_hash`, `amount`, `from_block_hash`, `momentum_acknowledged`) **ARE** committed under `Momentum.Hash` (so a `PoW` failure on an authentic `block_hash` proves `Momentum.Hash` itself is invalid and **does** enter `rejected_candidates`).
  Conversely, whenever verification fails on wire bytes **not** committed under `Momentum.Hash` — strictly:
  1. `AccountBlocks.len() != Content.len()` or `AccountBlocks[i].header() != Content[i]`;
  2. `AccountBlocks[i].compute_hash() != AccountBlocks[i].hash` (or any recursive `descendant.compute_hash() != descendant.hash` / `descendant_blocks_hash` mismatch — peer delivered tampered block body bytes not matching `Content[i].hash`);
  3. V1 momentum (`version == 1`) carrying non-zero `NextFusionPrice` or `NextWorkPrice` (excluded from V1 `Momentum.compute_hash()`!);
  4. Post-`DynamicPlasmaSpork` wire-encoded `DetailedMomentum` exceeding the `8 MiB` byte budget due to uncommitted fields; or
  5. Failures strictly in the **5 `AccountBlock` fields excluded from `AccountBlock.compute_hash()`** (`public_key`, `signature`, `base_plasma`, `total_plasma`, `changes_hash` — e.g. peer corrupted `block.signature` or `block.changes_hash` while keeping `block.hash == Content[i].hash`)
  — Stage 4 wraps the error in `ProtocolError::UncommittedBody` (`poisons_candidate_hash() == false`). The delivering peer is quarantined for `1h`, **without** inserting `Momentum.Hash` into `rejected_candidates` (`4,096` cap, `1h` TTL), so a malicious peer cannot poison a valid canonical momentum hash for honest peers!

#### Stage 3 — 8-Thread MVCC Snapshot State Prefetcher (`pipeline/prefetch_stage.rs`)
- `8` OS threads acquire the latest zero-`unsafe` 16-slot `AtomicView<FrontierView>` snapshot (`snap_tx_id = view.commit_tx_id()`) and pre-populate `HotStateCache` with positive/negative entries for every `Address`, `from_block_hash`, `[0x05]` mailbox key, and `ContractReceive` ancestor touched by the upcoming batch. Every cache fill passes `snap_tx_id` and is discarded under the shard lock unless `snap_tx_id == shard.committed_tx_id` (§4.4.2 C1).

#### Stage 4 — Single-Writer `InsertGuard` Executor, Stage 4b Off-Thread `ChangesHash`, & Stage 5 Flusher (`pipeline/commit_stage.rs`)
- Acquires `chain_insert_mu` (`L1`) and executes momentums sequentially against a pooled `mom_overlay: FlatOverlay` (layered over `StateView::Staged` reading `FlatOverlay -> B_staging -> B_frozen -> HotStateCache[T] -> durable StateSnapshot[T]`):
  1. **`AccountPool` IBD Fast-Path (`uncommitted_count == 0`) & Exact Intra-Momentum Account Chaining:**
     - `AccountPool` maintains `uncommitted_count: AtomicUsize`. When `uncommitted_count == 0`, Stage 4 skips `snapshot_uncommitted`, `AccountManager` map cloning, and `AccountPool::force_add_account_block_transaction`, and consumes `PreverifiedMomentum.detailed` by value (`0` `copy_account_blocks` clones!). Read misses on `AccountPool` return a stack `StableAccountView` without mutating `managers`.
     - **Intra-Momentum Same-Address Chaining:** Within a single momentum `h_i`, multiple sequential blocks for the **same `Address`** chain directly through `mom_overlay`: each `AccountBlock` `b` (plus any `descendant_blocks`) executes in a block-scoped `block_overlay: FlatOverlay` reading `[0x03]||b.address` state from `&mom_overlay`; extracts its sorted unprefixed patch (excluding account `[0x00..0x02]` frontier keys) for `AccountBlock.ChangesHash` verification (inline or Stage 4b); then writes `[0x03]||b.address||subkey` mutations **plus** account `set_frontier` keys (`[0x03]||addr||[0x00]`, `[0x03]||addr||[0x01]||hash`, `[0x03]||addr||[0x02]||be_u64(acct_h)` for `b` and descendants), `[0x08]||addr` ZNN balance mirrors, `[0x09]||hash -> AccountHeaderProto`, `[0x05]||hash -> be_u64(mom_h)`, and `[0x04]||to_addr` mailbox updates directly into `mom_overlay`! Thus the next block for `b.address` in `h_i` (and `apply_momentum`) observes all prior blocks' mutated state and `[0x00..0x02]` frontiers immediately. Once `mom_overlay` hands its patch to `B_staging` (`StagedBatchView` for `h_{i+1}`) and schedules `ChangesHash` verification in Stage 4b, `mom_overlay.clear()` reuses the arena with `0` reallocations.
  2. **Stage 4b — Off-Thread Streaming `ChangesHash` Verification & Strict Ordering Law (`B7 + C3`):**
     - Offloads `SHA3_256(Patch::dump())` computation for `AccountBlock.ChangesHash` and `Momentum.ChangesHash` onto worker threads within the current `B_staging` batch so SHA3 hashing does not stall Stage 4's serial VM loop.
     - **MANDATORY Ordering Law (Zero Error-Precedence or Side-Effect Drift):**
       1. **No action for height `j` before all lower heights (`< j`) clear Stage 4b:** Nothing for height `j` — neither error reporting, peer quarantine, `rejected_candidates` insertion, nor handoff of `B_staging` to Stage 5 — is acted upon until **all lower-height (`< j`) Stage-4b hash verdicts have returned `Ok`**!
       2. **Exact within-height error precedence for height `j`:** Whenever a check that fails at height `j` executes **after** `changesHash` in `go-zenon` (for example, `producer` verification in `verifier/momentum.go`!), Stage 4 **waits for height `j`'s Stage-4b `changesHash` verdict before reporting that post-`changesHash` error**, guaranteeing the exact Go sentinel error and quarantine/poisoning disposition!
       3. **Exact rewind & split error disposition on Stage-4b mismatch at height `i` (`C3`):** If Stage 4b detects a `ChangesHash` mismatch at height `i`, Stage 4 **discards `B_staging` entries for all heights `>= i`**, **unwinds all in-RAM materialized indexes (`SporkIndex`, `TimestampIndex`, `DelegationIndex`, `ChainCache::last_plasma`) for `>= i`**, flushes only the verified prefix `0..i` to Stage 5, and dispatches the exact error disposition matching `go-zenon` / `go-zenon-v1`:
          - **`AccountBlock.ChangesHash` mismatch** (excluded from `AccountBlock.compute_hash()`) -> non-poisoning **`ProtocolError::UncommittedBody`** (`poisons_candidate_hash() == false`: quarantine delivering peer, do NOT insert `Momentum.Hash` into `rejected_candidates`).
          - **`Momentum.ChangesHash` mismatch** (committed under `Momentum.compute_hash()`, yet commits to stored `AccountBlockProto` bytes including `AccountBlock.signature`, which is excluded from `AccountBlock.compute_hash()`!) -> **remembered validation error (`VerifierError::MChangesHashInvalid`, poisoning `rejected_candidates` per `go-zenon/verifier/errors.go:170`) ONLY when `Content.is_empty()`**; whenever **`Content.len() > 0`**, **ALWAYS** wrap in non-poisoning **`ProtocolError::UncommittedBody`** (`poisons_candidate_hash() == false`) unconditionally (matching `go-zenon-v1/internal/vm/supervisor/momentum_vm.go:238-242` — preventing an account owner from re-signing an included block with an alternate valid signature so all per-block checks pass while poisoning `Momentum.Hash`!).
          Proven equivalent to serial execution by Bend law **`stage4b_changes_hash_matches_serial`** in `sync_reorg` (shaped like `parallel_preverify_matches_serial`), including an explicit **alternate-valid-signature witness and mutant** verifying non-empty-content `Momentum.ChangesHash` mismatches never poison `rejected_candidates`.
  3. **Clean Prefix `0..i` Commit, Stage-5 Hand-Off & Non-Blocking `ImportDeferred`:**
     - Before closing `B_staging` (on any unified trigger: `count >= max_count`, `staged_bytes >= 64 MiB`, input queue empty, or `age >= 50 ms`), Stage 4 drains all pending Stage-4b verdicts for `B_staging`, then hands `B_staging` to Stage 5 as `B_frozen` (at most 1 `B_frozen` in flight). When Stage 5 signals completion of `B_frozen` (post-`fdatasync` + all-256-shard `HotStateCache` bump + `FrontierView(T+1)` swap), Stage 4 swaps out `B_frozen` and advances its base snapshot atomically at a momentum boundary (§4.4.2–4.4.3).
     - On mid-batch verification failure, `ExecError::VmRunPanic` (whole momentum overlay discarded, excluded from `rejected_candidates` per `sidechain_rejection.go:128`), `ErrUnknownActiveSpork` (with Stage-5 drain barrier!), or side-chain fork at index `i`, Stage 4 verifies Stage-4b verdicts for `0..i`, commits valid prefix `0..i`, and quarantines `batch[i].source_peer` only when attributable.
     - If `EmbeddedReceiveCache` raises `ProtocolError::ImportDeferred { until }` at index `i`, Stage 4 **never calls `sleep_until` on the OS worker thread** — it commits `0..i` and sends `PipelineControl::DeferSync { peer, resume_at: until, from_height: h_i }` back to Stage 1's async Tokio coordinator, which parks only that peer/session timer asynchronously via `tokio::time::sleep_until(until)`.

---

### 6.2 O(1) Materialized In-Memory Indexes (`crates/zenon-chain/src/indexes/`)

Eliminates every O(N) storage prefix scan and disk binary search on the consensus/RPC hot path:

| Index Struct | Memory at 15M Heights | Exact Data Structure & Update Rule | Replaced v1 Bottleneck & Speedup |
|---|---|---|---|
| **`SporkIndex`** (`spork_index.rs`, `~140` LOC) | `< 4 KiB` | `frontier_mask: AtomicU64` (bitmask of enforced `ImplementedSpork`s at current frontier) + `Arc<SporkTable>` mapping `spork_id -> (activated, enforcement_height, cache_active_height)`. Enforces **`height == 1 -> false`**, legacy **`Htlc -> BridgeAndLiquidity -> Accelerator`** implication ladder, and per-spork cache-active freshness (incl. delayed activation when `cache_active_height > enforcement_height`) for `AcknowledgementRequirement` (which has NO fixed age bound — `360` is `maximumCacheHeightDifference` / `maxPeerEmbeddedAckGap`, not a consensus age cutoff). Updated on `SporkContract` state writes & unwound on `pop()` / Stage-4b discard. | Replaces `0x04\|\|0x00` DB/cache scans on every momentum & `AcknowledgementRequirement` check -> **`~3 ns` (`1` atomic load, `0` allocs)**. |
| **`TimestampIndex`** (`time_index.rs`, `~130` LOC) | `~57 MiB` (`4B x 15M`) | Append-only pages of 65,536 momentums indexed by `height`, each with its first `timestamp_unix` and the seconds since then as `u32`. Bootstrapped sequentially from `HeightLog` in `< 150 ms` on open; `push` on stage/commit, `truncate` on `pop()` / Stage-4b discard. | Replaces `MomentumStore::get_momentum_before_time` disk `MomentumProto` binary search (`~15–24` DB reads) -> **`~40 ns` RAM `partition_point` (`0` DB reads)**. |
| **`DelegationIndex`** (`delegation_index.rs`, `~380` LOC) | `~8–20 MiB` | `frontier_id: HashHeight` + `active_pillars: HashMap<String, PillarEntry>`, `backer_to_pillar: HashMap<Address, String>`, delegator-scoped `znn_balances: HashMap<Address, U256>`, materialized `pillar_weights: HashMap<String, U256>`, **`512`-height `VecDeque<DelegationUndo>`** ring buffer (single-lock `compute_pillar_delegations_if_frontier(expected_id)` eliminates sibling-reorg ABA!). Updated incrementally by inspecting `Momentum` `Patch` deltas (`PillarInfo`, `DelegationInfo`, `[0x08]\|\|backer`) and unwound via `DelegationUndo` on `pop()` / Stage-4b discard. | Replaces full-DB prefix scans every 300s election tick (`< 20 µs`, `0` DB scans, proven equivalent by Bend theorem `delegation_index_matches_full_scan`), paired with **`ElectionManager::epoch_proof_cache`** (proof-hash-verified `4`-entry canonical epoch LRU) to eliminate the 288-tick loop in `get_pillar_delegations_by_epoch` (`api_impl.rs:109-142`). |

---

### 6.3 Concrete Consensus Boundaries (Zero Speculative Single-Impl Traits)

To avoid speculative single-implementation trait abstraction (`YAGNI`) while keeping consensus verification cleanly decoupled from storage and protocol mechanics:

- **Concrete `SealVerifier` (`crates/zenon-consensus/src/seal_verifier.rs`):** Implements `LegacyDposV1` momentum seal & producer verification directly as a concrete struct over `StagedBatchView` / `FrontierView` (no `ConsensusSwitcher`, `MempoolDisseminator`, or `OrderedSubDag` speculative traits!).
- **`EpochStatsProvider`:** Concrete methods on `Consensus` backed by `DelegationIndex` + `TimestampIndex` + `Consensus` table (`3 x 2,016` sharded LRUs).
- **`FinalityWatermark` on `VersionedStore` (`crates/zenon-store/src/versioned.rs`):** Kept **ONLY as a default-`0` `AtomicU64`** (`finalized_height: AtomicU64::new(0)`), **never set in production** in v2. Explicitly tested (both unit tests and Bend `elections_index::finality_watermark_clamps_reorg_depth`) to leave the existing **30-deep reorg cap at `chain_bridge.rs:51`** 100% unchanged when `finalized_height == 0`!

---

## 7. Pillar 5 — Concurrency Rank Collapse (`L0`–`L7`), P2P, Pillar, Hardened RPC & Deterministic `MockNode`

### 7.1 Strict Ascending Lock Hierarchy (`L0`–`L7`), Unlock-Before-Callback Law & Lifecycle Order

`zenon-rs` v2 collapses the brittle 6-level synchronous mutex hierarchy and mixed `parking_lot` / `tokio::sync` bridges into **eight strict ascending lock ranks (`L0` outermost -> `L7` leaf)**. In `#[cfg(debug_assertions)]` builds, a thread-local `CURRENT_LOCK_RANK: Cell<u8>` asserts `prev_rank < new_rank` on every `zenon_common::sync::{Mutex, RwLock}` acquisition, turning any potential lock-order inversion into an immediate deterministic test failure:

| Rank | Lock Owner & Field | Sync Type | Protected State & Acquisition Law |
|---:|---|---|---|
| **`L0`** | `Node::lifecycle_mu` + `DirLock`, `PillarWorker::working_mu` | `tokio::sync::Mutex` + OS `File::try_lock`, `std::sync::Mutex<()>` | Serializes `Node::start()`, `unwind_start()`, and `Node::stop()`. Held only during node lifecycle transitions; `unwind_start()` calls internal unlock-free helpers (never re-locking `L0`). `PillarWorker::working_mu` (Go `working`) serializes producer slots: the slot acquires the chain insert lock (`L1`) and every lower-ranked lock **inside** it, so it ranks `L0` (Phase 7: moved from `L2`, which would have made the slot's `L1` acquisition an inversion). It is never held across lifecycle transitions and the two `L0` locks are never nested. |
| **`L1`** | `MomentumPool::chain_insert_mu` (`InsertGuard`) | `std::sync::Mutex<()>` | Single-writer canonical chain mutation token. Held **only** by Stage-4 executor, tip insert, `pop()` (after Stage-5 drain barrier), or `PillarWorker` candidate commit (**released before P2P broadcast!**). |
| **`L2`** | `SwitcherServer::p2p_mu`, `RpcServer::sub_mu` | `tokio::sync::Mutex` / `std::sync::Mutex` | Subsystem cutover/subscription serialization. (`PillarWorker::working_mu` moved to `L0` in Phase 7: inside its `L0` producer slot the worker triggers the Stage-5 drain barrier, briefly acquires `L1` to commit its generated momentum, and **drops `L1` before broadcasting over P2P (`L3`)**.) |
| **`L3`** | `PeerSet::peers_mu` -> `Peer::state_mu` | `std::sync::RwLock` -> `std::sync::Mutex` | Active P2P/protocol peer table (`RandomState` maps, C6) -> per-peer head/known-LRU state. **Never** hold `L3` across `peer.disconnect()` or bounded channel sends. |
| **`L4`** | `AccountPool::ap_mu` | `std::sync::Mutex<PoolState>` | Uncommitted per-address `FlatOverlay` chains + `DynamicPlasma` state (merged into `PoolState`, eliminating the `accountPool.changes` vs `plasmaMu` ordering hazard!). |
| **`L5`** | `VersionedStore::commit_mu` (Stage-5 flusher / post-drain `pop()`), `ConsensusStore::cache_mu`, `AtomicView` 16-slot `RwLock<Arc<T>>` | `std::sync::Mutex` / striped `std::sync::RwLock` | Disk superblock commit serialization (`HeightLog` + `redb` `WriteTransaction`); `ConsensusStore` uses `3 x 2,016` sharded point/election `LruMap`s alongside `ElectionManager`'s proof-hash-verified `4`-entry `epoch_proof_cache` `LruMap` (**readers never touch `commit_mu`** — they clone `Arc<FrontierView>` from a striped zero-`unsafe` 16-slot `RwLock`!). |
| **`L6`** | `HotStateCache` (256 shards, ascending `0..256`), `SporkIndex`, `TimestampIndex`, `DelegationIndex`, `WalletManager` | Leaf `Mutex` / `RwLock` / `AtomicU64` | **Strict leaf locks:** code holding an `L6` guard **MUST NEVER** acquire any `L0`–`L6` lock (`only L7 ChannelLogger` permitted). `HotStateCache` is written ONLY by Stage-5 flusher on commit and Stage 4 on `pop()` post-drain (§4.4.2 C1). `WalletManager` scrubs keys via `Zeroize` on lock/drop. |
| **`L7`** | `ChannelLogger` (`std::sync::mpsc::channel`, at most `4,096` waiting lines) | Zero-`unsafe` MPSC channel with an atomic count | **Terminal leaf:** never blocks below `CRIT`, so it is safe to invoke from any rank `L0`–`L6`. (`EventPrinter` formats asynchronously via `ChannelLogger`, never calling `println!` under `L1`.) |

#### Mandatory Unlock-Before-Callback Law
Event hubs (`MomentumEventHub`, `ConsensusEventManager`, `SubscribeServer`, `PeerSet`) store `Arc<[Arc<dyn Listener>]>` slices (copy-on-write on rare register/unregister), clone the `Arc` pointer in `O(1)`, **drop all locks**, and only then dispatch notifications. No lock in `MomentumPool`, `AccountPool`, `Consensus`, or `PeerSet` is ever held across listener callbacks, socket `.await` writes, or blocking channel sends.

#### Deterministic `Start` & `Stop` Ordering (Including Stage-5 Drain & 5-Second Graceful RPC Drain!)
- **Startup (`Node::start`):**
  1. Acquire exclusive `DirLock` (`<DataDir>/.lock` via `File::try_lock()`) + verify no legacy LevelDB (`MANIFEST-*`/`*.ldb`) or v1 `fjall` (`keyspaces/`) files exist in `<DataDir>`.
  2. Raise process `RLIMIT_NOFILE` to `>= 2,048` (`min(hard_limit, 16_384)` on macOS/Linux).
  3. Start `ChannelLogger` background flusher.
  4. Open `zenon-store` (`StateBackend` + `HeightLog` crash reconciliation + Stage-5 FIFO flusher thread) -> initialize `Chain` (`Genesis`, `SporkIndex`, `TimestampIndex`, `DelegationIndex`, fail-closed startup check for unimplemented active sporks).
  5. Start `Consensus` -> `WalletManager` -> `SubscribeServer` & `RpcServer` (`:35997` HTTP, `:35998` WS) -> `PillarManager`.
  6. Start **`ProtocolManager` + `SwitcherServer` (`:35995` P2P) LAST** so inbound peers never hit uninitialized subsystems.
- **Shutdown (`Node::stop` — Reverse Order with RPC Pre-Close & Stage-5 Drain):**
  1. Stop `PillarManager` (cancel active slot & join worker task).
  2. **Gracefully stop `RpcServer` & `SubscribeServer` with a `5s` bounded drain timeout BEFORE closing storage** — stops accepting new HTTP/WS requests, cancels subscriptions, and waits up to `5s` for in-flight RPC handlers to drop their `Arc<FrontierView>` snapshots so no handler ever reads a closed DB!
  3. Stop `ProtocolManager` (terminate Stages 1–4b pipeline & join OS worker pools) -> stop `SwitcherServer` & flush `AtomicSnapFile` (`peerDB`/`nodeDB`).
  4. Stop `Consensus` -> close & `Zeroize` `WalletManager`.
  5. **Drain Stage-5 FIFO flusher barrier** (`B_staging` + `B_frozen` flushed & `fdatasync`'d cleanly, thread joined) and close `Chain` / `zenon-store`.
  6. Flush & join `ChannelLogger` -> release `DirLock`.

#### As Built in Phase 7 (`crates/zenon-node/src/node/node.rs`, `zenon/zenon.rs`) — Authoritative Order
The implemented order differs from the planned list above where marked **(deviation)**; the bound steps name their test and `scripts/mutations/p7.json` mutation.
- **`Node::new`:** acquire `<DataDir>/.lock` (`DirLock`) -> `ZenonImpl::new` (legacy LevelDB / v1 `fjall` data-dir rejection BEFORE any store file is written, then open `zenon-store`, resolve the genesis and plasma profile, open `Chain` and commit or check the genesis with `Chain::init_genesis`, incl. the **fail-closed unimplemented-active-spork check** — `zenon::zenon::tests::start_fails_closed_when_an_unimplemented_spork_is_active_at_the_frontier`, mutation `node_zenon_init_fails_closed_on_unimplemented_spork`) -> create the wallet directory and open the producer keyfile -> build the dual-stack `SwitcherServer` and attach the `Libp2pSpork` activation listener. A construction failure releases everything acquired so far.
- **`Node::start`:** `Zenon::init` (`Chain::init`, which repeats these checks; then consensus, event printer, subscribe, pillar) -> `Zenon::start` (chain -> consensus -> event printer -> subscribe -> spork listener registered **and checked once against the stored frontier** by `attach_spork_listener` — `zenon::mock::zenon::tests::spork_listener_attached_at_start_fires_for_an_already_active_spork`, mutation `node_spork_listener_checked_at_start` -> `ProtocolManager`) -> HTTP/WS RPC -> `PillarManager` -> **P2P `SwitcherServer` LAST**. **(deviation)** `ProtocolManager` starts inside `Zenon::start`, before the RPC endpoints; it only serves peers admitted by the switcher, which starts last. **(deviation)** `RLIMIT_NOFILE` is not raised (that needs `setrlimit` FFI, forbidden by `#![forbid(unsafe_code)]`); the OS limit applies. `ChannelLogger` is created by `zenon-app` before the node is built.
- **Fatal failure:** the core records it and cancels `Zenon::halted`. `znnd` (`cli::run_until`) and the controller of `libznn` wait for that and stop the node, like in `go-zenon-v1`; the node does not stop itself (`node::tests::a_node_that_cannot_go_on_is_stopped_by_who_runs_it`).
- **`Node::stop`:** (1) pillar producer (`Zenon::stop_producer`: the event loop is cancelled and an in-flight slot is force-stopped, as is a slot that reaches its deadline — `supervise_slot`, `tests::manager_gate_test::test_slot_deadline_and_loop_cancel_force_stop_the_producer_task`, mutations `pillar_slot_deadline_force_stops_producer` / `pillar_loop_cancel_force_stops_producer`) -> (2) HTTP/WS RPC, whose calls end at once and whose connections have `1 s`, **before any storage closes** -> (3) P2P `SwitcherServer` -> (4) the rest of the core in `Zenon::stop`: subscribe, `ProtocolManager`, event printer, task group, consensus, then the Stage-5 drain barrier + store close (`Chain::stop`) -> (5) `WalletManager` -> (6) release `DirLock`. Steps (1) -> (2) -> (4) are bound by `node::tests::test_p7_stop_order_producer_then_rpc_then_storage` (mutations `node_stop_producer_before_rpc`, `node_stop_rpc_before_storage_close`). **(deviation)** the switcher stops before `ProtocolManager` (planned: protocol first). Every step runs even when an earlier one fails; errors are joined.

---

### 7.2 `zenon-p2p` Architecture Upgrade & Post-`Libp2pSpork` Transport Spec

1. **Zero-`BoxFuture` Transport & Unified `ProtoRw` (`crates/zenon-p2p/src/proto_rw.rs`):**
   - Replace trait-object `BoxFuture<'_, ...>` per-frame heap allocations (`server.rs:14-32`, `message.rs:176-249`) with native Rust 1.90 `async fn` in internal traits + a concrete `FrameIo` enum (`LegacyRlpx(RlpxIo)` | `ModernStream(LengthPrefixedIo)` | `TestPipe(MsgPipeRw)`).
   - **Delete copy-pasted `ProtoRw` & redundant Go `wstart`/`werr` token channels** (`legacy/peer.rs:142-255` and `libp2p/peer.rs:70-186`): a single shared `ProtoRw` acquires `writer_mu: tokio::sync::Mutex<FrameWriter>` directly (`-2` channel roundtrips and `-1` async mutex per outbound P2P frame!).
2. **Transport-Neutral `PeerIdentity`, Hash-Flooding Protection (`C6`) & Preserved DevP2P Hardening:**
   - Replace leaky 64-byte secp256k1 `discover::Node` on `p2p::Server`/`Peer` with `PeerIdentity { id: PeerKey, endpoint: SocketAddr, transport: TransportKind }`.
   - **All peer-keyed & network-reachable maps** (`PeerSet`, `BroadcastQueue` known-hash LRUs, `NodeDb`, `PeerDb`, Kad routing tables, inbound origin counters) **MUST use `std::collections::hash_map::RandomState`** (§3.3.9 C6).
   - Preserve 100% of DevP2P security & wire rules: `handshakeFrameSize = 2,057B` verifying egress/ingress MAC **before** decrypting frame length, stack-cloned `Sha3_256` running MACs (`0` allocs), disconnect code `0x0c` (`DiscSubprotocolError`), and PR #353 `enode://` validation.
   - Preserve outbound per-peer `BroadcastQueue` (`1,024` messages / `16 MiB` byte budget: `TxMsg` overflow disconnects peer with `DiscUselessPeer`; momentum overflow drops message **without** marking hash known).
3. **Event-Driven Zero-Gap `SwitcherServer` Cutover (`crates/zenon-p2p/src/switcher/`):**
   - Deletes the `1s` timer-polling loop (`switcher/server.rs:367-495`). Subscribes directly to `SporkIndex::watch_libp2p_activation()` (`tokio::sync::watch`).
   - On activation at `Libp2pSpork` `enforcement_height`: pre-builds `ModernServer` state (loading `PeerDb` `AtomicSnapFile` and secp256k1 identity), **stops `LegacyServer` OUTSIDE `p2p_mu`** so TCP/UDP `:35995` unbinds cleanly without blocking readers, binds `ModernServer` on `:35995`, and atomically swaps `AtomicView<ActiveBackend>` (`< 5 ms` transition window).
4. **Post-`Libp2pSpork` Wire-Exact Transport Specification (Accepted `D2 = P2P-A`, `~2,060` LOC in `crates/zenon-p2p/src/modern/`, `0` Extra Crates; `rust-libp2p` Retained Until Phase 8):**
   - **Why Purpose-Built Over `rust-libp2p` (L1 Precedent):** Following **Polkadot/Parity's `litep2p`**, **Reth**, and **Commonware**, Zenon's post-`Libp2pSpork` network uses **zero** Gossipsub, QUIC, Relay, AutoNAT, WebRTC, or Bitswap — only stream-oriented `/znn/eth/1` and `/znn/kad/1.0.0` (`FIND_NODE`) plus `/ipfs/id/1.0.0` and `/ipfs/ping/1.0.0` over `TCP + /multistream/1.0.0 + Noise XX + /yamux/1.0.0`. Replacing `rust-libp2p` eliminates its `349`-crate (`76%` lockfile) footprint and `2,280` prod LOC (`+ 1,878` inline tests) of `SwarmShared` adapter glue (`zenon-p2p/src/libp2p/server.rs`).
   - **Mandatory Retention of `rust-libp2p` Until Phase 8 for 3-Way Live Interop:** Because `Libp2pSpork` is not yet active on mainnet, `rust-libp2p` (`libp2p` + `libp2p-stream`) stays in-tree through Phase 7 as an in-process reference backend so Phases 6–8 can verify **3-way live interop (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`)** before evicting `libp2p`/`libp2p-stream` in Phase 8!
   - **Primary Implementation Modules (`P2P-A`):**
     - `multistream.rs` (`~120` LOC): `/multistream/1.0.0` varint-length-prefixed `\n`-terminated protocol negotiation (`ls` / exact match / `na`).
     - `chacha20poly1305.rs` (`~160` LOC) + `noise_xx.rs` (`~350` LOC): `Noise_XX_25519_ChaChaPoly_SHA256` 3-message handshake (`-> e`, `<- e, ee, s, es + payload`, `-> s, se + payload`) using `curve25519-dalek` Montgomery X25519, `sha2::Sha256` HKDF, our hand-rolled ~160-LOC RFC 8439 `ChaCha20-Poly1305` AEAD (**validated against full RFC 8439 + Wycheproof test vectors**, `0` extra crates), and `libp2p` `NoiseHandshakePayload` protobuf accepting **BOTH `Secp256k1 (2)` (33B compressed + ECDSA sig) AND `Ed25519 (1)` (32B pubkey + Ed25519 sig) remote peer identities** over `"noise-libp2p-static-key:" || static_x25519_pub`, deriving exact `PeerId` identity multihashes (`0x00 || varint(len) || PublicKeyProto`)!
     - `yamux.rs` (`~650` LOC): `/yamux/1.0.0` 12-byte big-endian frame header (`version=0, type, flags, stream_id, length`), `256 KiB` initial stream flow-control windows with `WindowUpdate` backpressure, `Ping`/`GoAway`, max `256` concurrent streams/peer.
     - `protocols.rs` (`~780` LOC): `/ipfs/ping/1.0.0` (32B echo), `/ipfs/id/1.0.0` / `/znn/id/1.0.0` (`Identify` protobuf), `/znn/kad/1.0.0` (Kademlia `FIND_NODE` protobuf RPC + 256 k-buckets, `alpha = 3`, `k = 20`), and `/znn/eth/1` (`[be_u32(code) || be_u32(len) || RLP(payload)]`). Enforces `maxPeers = 60`, `reservedOut = 16`, `maxInPerOrigin = 11` per `/16` IPv4 or `/48` IPv6 subnet, and existing hand-rolled UPnP/NAT-PMP.
   - **Explicit Phase 6–8 Interop & Flow-Control Verification Focus:** Dedicated differential & stress tests validate **(a) Yamux `256 KiB` window flow control** (`WindowUpdate` replenishment thresholds, multi-window `<= 10 MiB` RLP body transfers without head-of-line deadlock, `SYN`/`FIN`/`RST` half-close state machine, and rogue `GoAway`/zero-window slow-loris peers), **(b) `go-libp2p-kad-dht` `FIND_NODE` interop** (exact protobuf `Message` wire encoding, 256-bit SHA-256 XOR closeness routing, `alpha = 3` iterative lookup convergence, and `k = 20` `Peer` multiaddr synthesis), and **(c) 3-way live interop (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`)** covering both secp256k1 and Ed25519 peer identities before `rust-libp2p` is deleted in Phase 8.
   - *Contingency Reference — Non-Selected Option P2P-B:* `ModernBackend` isolates `crates/zenon-p2p/src/modern/` cleanly so trimmed `rust-libp2p` (`0.54`, without `upnp`/`autonat`/`macros`) remains a non-selected contingency reference with zero `zenon-protocol` surface impact.

#### As Built in Phase 8 Wave A (`crates/zenon-p2p/src/modern/`) — Authoritative Over Items 3–4 Where They Differ

- **Sole post-spork backend:** `SwitcherServer::build_libp2p` starts `modern::backend::ModernBackend` — the Zenon-level `p2p/libp2p/{server,peer,stream_rw,peerdb,bootstrap,identity}.go` port (peer table, `do_proto_handshake`, inbound reservation and per-origin bounds, Go `BasicConnMgr`, identify observed-address quorum, dial backoff, `PeerDb` warm bootstrap, DHT discovery) running on `modern::ModernServer`. A transport driver (`run_transport_driver`) replaced the `rust-libp2p` Swarm driver; `ModernServer` gained identify-on-connect (Kademlia insertion gated on the peer advertising `/znn/kad/1.0.0`), `ModernEvent`s, iterative `FIND_NODE` lookups (`alpha = 3`, `k = 16` as in go-zenon-v1, for lookups as well as answers), up to 8 sessions per peer (go-libp2p's limit; one more is refused), `max_peers` on dials, and `close_peer_now` (synchronous close under `peer_mu`, Go `ClosePeer` parity). Multiaddrs and base58btc PeerIds are hand-rolled (`modern/multiaddr.rs`); DNS multiaddrs resolve through `tokio::net::lookup_host`; `nat_port_map` uses the hand-rolled `legacy::nat` UPnP/NAT-PMP. `src/libp2p/` and `libp2p` + `libp2p-stream` are deleted.
- **Parity with go-zenon-v1 (`internal/p2p/libp2p` at `5bc3368`), which is the reference where it differs from go-zenon:** two nodes that dial each other keep the stream opened by the lower node id, provided both list the marker protocol `/znn/eth/1/tiebreak` in Identify; a peer without the marker keeps whichever stream it adopted first. A stream can be replaced only within 5 s of its adoption, and its teardown never touches the one that replaced it. Refusals name their reason in a Disc message. `modern/conn_limiter.rs` holds go-libp2p's connection limits per address and network, `modern/dialer.rs` its order and delays for dialing several addresses of one peer. See `docs/TEST_MIGRATION_LEDGER.md` §16.
- **3-way live interop sign-off (before deletion):** `P2P-A <-> rust-libp2p` in-process (transport: secp256k1 and Ed25519 in both dial directions; Zenon level: `ModernBackend` <-> `Libp2pServer` exchanging all 9 Go-oracle eth/61 messages both ways), `P2P-A <-> go-zenon` live with real `go-libp2p v0.33.2` (go-zenon `p2p/libp2p.Server` <-> `ModernBackend` all 9 messages both ways; raw go-libp2p host <-> `ModernServer` for secp256k1 and Ed25519 both ways: Noise XX, Yamux, `/ipfs/id/1.0.0`, `/ipfs/ping/1.0.0`, `/znn/kad/1.0.0` `FIND_NODE`, `512 KiB` `/znn/eth/1`), and `rust-libp2p <-> go-zenon` (all 9 messages). See `docs/TEST_MIGRATION_LEDGER.md` §11.1. After eviction the go-libp2p wire is pinned in-tree by the `testdata/vectors/p2p.json` `libp2p_wire` golden vectors (`tools/go-oracle`, real go-libp2p / go-libp2p-kad-dht: Noise handshake payloads for Ed25519 and secp256k1 — each proven by a real go-libp2p Noise handshake at generation time — Kademlia `FIND_NODE`/`PING` protobufs, and Identify), checked by `crates/zenon-p2p/tests/oracle_parity.rs`.
- **Lockfile:** `check_dag.py --phase 8` reports `15 <= 15` direct crates and `0` duplicate versions (`k256` / `ed25519-dalek` build without `std`, whose `rand_core/std` pulled a second `getrandom 0.2`; `k256/precomputed-tables` needs `std` and is therefore off — it only speeds generator multiplication in signing/key derivation, not verification; `serde 1.0.228` and `tokio-macros 2.7.1` are pinned because their next releases move to `syn 3` while `curve25519-dalek-derive` / `zeroize_derive` stay on `syn 2`). The external lockfile count is `73` (`459` with `33` duplicated names at Commit 0 `6862402`: `-84%`). Every remaining crate is in the transitive closure of one of the 15 locked direct crates (including target-specific `windows-sys` / `wasi` / `r-efi` / `wasip2` / `fiat-crypto` entries that `Cargo.lock` always records), so the original `<= 60` budget (`~56` estimate) is not reachable without replacing locked direct crates (`aes-gcm`, `ctr`, `getrandom`, ...). Phase 8 Wave B1 therefore freezes the measured floor with a small margin: `check_dag.py --phase 8` enforces `<= 15` direct crates, **`<= 75` external lockfile entries (`73` as built)** and `0` duplicate versions.

---

### 7.3 `zenon-pillar`, `zenon-node`, Hardened JSON-RPC & Deterministic `MockNode`

1. **Single Shared `Arc<Supervisor>` & Zero-Clone `Genesis`:**
   - Construct **one** `Arc<Supervisor>` on `Zenon` and share it across `ChainBridge`, `PillarManager`, and `LedgerApi::publish_raw_transaction` (fixing the bug in `ledger.rs:100-104` that allocated a fresh `Supervisor` per RPC transaction!).
   - Change `Genesis::genesis_momentum(&self) -> &Momentum` and `genesis_blocks(&self) -> &[AccountBlockTransaction]` to borrow immutable slices instead of deep-cloning 14,094 headers + full `Patch` per call.
2. **Event-Driven `PillarWorker` & Zero-Copy K-Way Max-Heap `ContentSelector` (`crates/zenon-pillar/`):**
   - Replace `tokio::runtime::Handle` smuggling, cross-task `OwnedMutexGuard`, `catch_unwind`, `100ms` sleep polling, and raw `println!` (`manager.rs:152-215`, `worker.rs:132-151`) with a dedicated `PillarWorker` task receiving `ProducerEvent`s over a bounded channel with `tokio::time::timeout_at(slot_deadline, ...)`.
   - `AccountPool::snapshot_pending_heads()` returns cheap `Vec<AccountChainCursor>` over `Arc<AccountBlock>` (`0` block clones!).
   - `ContentSelector` drives a `BinaryHeap` K-way merge over per-account cursors using cached `block.rlp_len()` and `block.proto_len()`, enforcing **all 5 consensus budgets** (`8,384,512B` RLP wire, `8,388,608B` Protobuf, `MaxBasePlasmaInMomentum` / `MaxUserPlasma`, `MaxContractBlocks`, `MaxAccountBlocks`), `skipped_addresses` height contiguity (`content_selector.go:325-335`), and **exact tie-break polarity**:
     - `AccountPool` same-height replacement tie-break: **smaller `Hash` wins (`new.hash < cur.hash`)**.
     - `ContentSelector` cross-address K-way heap tie-break: **larger `Hash` wins (`a.hash > b.hash`)**.
3. **`ConsensusCache` Cold-Start Bug Fix (`crates/zenon-node/src/rpc/api/embedded/consensus_cache.rs`):**
   - Fixes `get_arc()` (`lines 127-171`) returning `(None, None)` (`0` pillar weight / empty stats) on the first RPC call! Uses singleflight `tokio::sync::Notify`: if `snapshot.is_none()`, the first caller awaits the initial refresh completion before returning `Arc<ConsensusCacheSnapshot>` (`0` `HashMap` cloning on subsequent hits), and tracks the refresh task in `Zenon`'s `TaskGroup` so `stop()` joins it deterministically.
   - *Superseded:* go-zenon-v1 has no such cache. `embedded.pillar` computes its ranking once per frontier (`embedded/pillar.rs`).
4. **Hardened Lock-Free JSON-RPC 2.0 Dispatcher (`crates/zenon-node/src/rpc/`):**
   - Deletes the 7,135-LOC Go-port RPC/HTTP stack (`axum` + `tokio-tungstenite` + `reqwest` + `raw.rs` + `client.rs` server-mux), replacing it with `~1,800` LOC of clean typed method dispatch over our minimal HTTP/1.1 (`:35997`) & RFC 6455 WS (`:35998`) transport (§3.3.7):
   - **Zero `spawn_blocking` on Read RPCs:** All 70+ read-only RPC methods (`ledger.*`, `embedded.*`, `stats.*`) execute directly in-memory against lock-free `AtomicView<FrontierView>`, `HotStateCache`, and O(1) indexes (`SporkIndex`, `TimestampIndex`, `DelegationIndex`) in microseconds (`0` `spawn_blocking` thread hops, `0` `catch_unwind`!). Batch requests execute up to `64` items concurrently while enforcing the **`1,000`-item batch cap** and **`25,000,000`-byte (`25 MB`) batch response size cap** (returning `-32003` on overflow).
   - **100% JSON Schema Quirk Preservation:** Preserves all 15 namespaces / 78 methods, `"usedPlasma"`, `"timestamp"`, `"projectID"`, `"exceptedBlockNum"` (intentional `go-zenon` spelling in `EpochPillarStats`), PascalCase `PlasmaVariables` & `TimeChallengeInfo`, `"data":""` empty-slice normalization, and `omitempty` strictly on `DetailedMomentumList.more` only.
5. **`libznn` FFI Safety (`crates/zenon-app/src/libznn.rs`):**
   - `RunNode`, `RunNodeWithConfig`, and `StopNode` catch fatal node halts (`ErrUnknownActiveSpork`, `ErrCanonicalStateUncertain`) and return C error codes cleanly. No node calls `std::process::exit`, so an embedded desktop/mobile host process goes on; `znnd` ends with exit code 2 after it stopped the node (`src/cli.rs`).
#### As Built in Phase 7 — Kept RPC Server, Hardened Transport & `MockNode` (Authoritative Over Items 4 & 6)
- **RPC server (deviation from item 4):** the Go-port `rpc/server` dispatcher (`Server`, per-connection `Handler`, `ServiceBuilder`, subscriptions; with `rpc/transport`, about `10.6k` lines in non-`tests*` source files, inline unit tests included) was **kept** rather than rewritten as a `~1,800`-LOC typed dispatcher; only the `axum` / `tokio-tungstenite` / `reqwest` layer under it was replaced by the minimal in-tree transport `rpc/transport` (`conn.rs` HTTP/1.1 server loop, `ws.rs` RFC 6455, `gzip.rs`, `client.rs`, `url.rs`, `sha1.rs`). Read methods are registered with `ServiceBuilder::method_inline` (`77` methods, run on the connection task), `ledger.publishRawTransaction` with `method` (`spawn_blocking`), and `stats.osInfo` with `method_async` (cached, §3.3.10). **Batch items execute sequentially** (not `64`-wide), yielding to the scheduler between items (`rpc::server::tests::test_batch_yields_to_other_tasks_between_inline_items`, mutation `node_rpc_batch_yields_between_items`); `64` (`MAX_CONCURRENT_CALLS_PER_CONN`) bounds concurrently executing *messages* per persistent connection. The `1,000`-item batch cap and the `25,000,000`-byte batch response cap (`-32003`) are as specified (Bend Suite #11 `selector_rpc`).
- **HTTP/1.1 framing = Go `net/http` (`rpc/transport/conn.rs`, `http.rs`):** a request target is absolute-form only when it starts with an RFC 3986 scheme followed by `://`, so an origin-form `/?x=://host/` never overrides `Host` (mutation `node_rpc_uri_absolute_form_requires_scheme_prefix`); `Transfer-Encoding` is ignored and dropped on HTTP/1.0 (`Content-Length` frames the body), and on HTTP/1.1 only ONE field whose value is exactly `chunked` is accepted — a coding list (`gzip, chunked`), a non-`chunked` coding or a second field is `501` with Go's `Unsupported transfer encoding` body; conflicting `Content-Length` values are `400`, even alongside `chunked` (which then drops `Content-Length`); chunk-size lines must end in CRLF and their size token is `1..=16` ASCII hex digits (`+4a`, ` 4a`, `0x4a` are `400`); chunk data must be followed by exactly CRLF; a chunked body over `5 MiB` is `413`. The head-terminator scan resumes where the previous read stopped (O(N) for slowly trickled heads).
- **WebSocket limits:** the server path caps messages at `WS_MESSAGE_SIZE_LIMIT = 15 MiB` (`1009`), charged cumulatively across fragments; RSV bits and a new data frame inside an open fragmented message are `1002` (real-socket tests + `p7.json`).
- **gzip:** responses compress with a fixed-Huffman deflate whose LZ77 hash chains are bounded by the `32 KiB` window (`head` + `prev` = `65,536` `u32` slots, `256 KiB` per response, independent of response size).
- **`MockNode` (deviation from item 6):** `MockNode` is a type alias of the retained `MockZenonImpl`, which runs the real `Chain`, `ConsensusImpl`, shared `Supervisor` and real `PillarManager`s over an in-memory `zenon-store` with a frontier-driven clock; it does **not** run `Verifier`, `ChainBridge` or `ProtocolManager` (`verifier()` / `protocol()` return `None`). Log scraping and the double `generate_auto_receive` execution are gone as planned: the producer's single auto-receive execution reports a typed `ExecutionReceipt` through the pillar `ReceiptListener`, `call_contract` returns `ContractCallResult { receipt, error }`, and broadcaster observations are a typed `MockEvent` log (`MomentumInserted`, `AccountBlockInserted`, `AccountBlockRejected`).

6. **Deterministic `MockNode` (Deleting Log-Scraping & Double VM Execution in `zenon/mock/zenon.rs`):**
   - Replaces the 1,474-LOC `MockZenonImpl` (which omitted `Verifier`/`ChainBridge`/`ProtocolManager`, scraped `tracing` debug strings via `MockTracingSubscriber`, and **executed `supervisor.generate_auto_receive` twice** per contract call!) with `MockNode` wrapping the **real `Zenon` engine** over in-memory `zenon-store` + `MockClock` + `Arc<ProtocolParams>`.
   - `Broadcaster::create_account_block` and `PillarWorker` return a typed `ExecutionReceipt { send_hash: Hash, receive_hash: Option<Hash>, vm_error: Option<VmError> }`, giving `MockNode::call_contract` exact typed contract error assertions with single execution and zero global log subscribers.

---

## 8. Non-Negotiable Consensus Parity Invariants, Ledgers & 11-Suite Formal Verification Upgrade

### 8.1 Master Consensus Parity Checklist & B11 Counterexample Classifications (Zero Regressions Permitted)

Every single phase PR MUST preserve 100% byte-for-byte parity on all protocol invariants below:

| Domain | Non-Negotiable Invariant (`go-zenon/dev` @ `175f3056` + PRs #339, #344, #346, #347, #350, #353) |
|---|---|
| **Protobuf Wire** | 4 schemas with exact tags: **`AccountBlockProto` skips tag `16`** (`15: fusedPlasma`, `17: difficulty`); `ProducerDetailProto.{factualNum,expectedNum}` use **`fixed32` (wire type 5)**; `AccountBlockProto.amount` = 32B BE left-padded (`>=2^256` un-truncated via `WireInt`, `0 -> [0;32]`); `ConsensusPointProto` & `PillarDelegationProto` weights = **minimal BE** (`0 -> []`); `ConsensusPointProto.{prevHash,endHash}` decode `[] -> Hash::ZERO` (all other `HashProto`/`AddressProto` require exact `32B`/`20B`); deterministic `Point.content` sorted by `name`; iterative `MAX_DESCENDANT_DEPTH = 10_000`. |
| **RLP & P2P Wire** | Iterative stack-safe RLP in `zenon-common::rlp` (`L0`, `<= 10 MiB`); `AccountHeader` = nested `[Addr[20], [Hash[32], Height]]`; `Nonce` = `[[8B]]` (`0xc9 0x88 \|\| 8B`); `Amount` = minimal unsigned BE (`0 -> 0x80`, negative rejected); `Momentum` omits `Timestamp`/`producer` & trims trailing `0` `NextFusionPrice`/`NextWorkPrice`; `DetailedMomentum` rejects `0x80` nil; `/znn/eth/1` = `[be_u32(code) \|\| be_u32(len) \|\| RLP]`; `/znn/kad/1.0.0` DHT. |
| **JSON Wire** | Iterative `MAX_DESCENDANT_DEPTH = 10_000`; `MAX_AMOUNT_DIGITS = 77` pre-parse guard; `"data":""` empty normalization (`DetailedMomentum` rejects `null` entries in `accountBlocks`); Unicode simple case-folding (`K -> k`, `ſ -> s`, last-key-wins); `"exceptedBlockNum"` preserved. |
| **Preimage Hashes** | `HashHeight.bytes()` (40B) = `hash[32] \|\| be_u64(height)` vs **`AccountHeader.bytes()` (60B) = `addr[20] \|\| be_u64(height) \|\| hash[32]`**; empty `data`/`descendants`/`content` hash to **`SHA3_256(b"")` (`a7ffc6f8...`), NEVER `Hash::ZERO`**; `Momentum::compute_hash` hashes `content` **in exact list order without sorting** and includes `next_fusion_price`/`next_work_price` **ONLY when `version >= 2`**. |
| **`ChangesHash` & Keys** | `SHA3_256(Patch::dump())` matches `goleveldb.Batch.Dump()` (`0x01 \|\| uvarint(\|k\|) \|\| k \|\| uvarint(\|v\|) \|\| v` Put, `0x00 \|\| uvarint(\|k\|) \|\| k` Delete); per-block overlay keys sorted lexicographically (`AccountBlock.ChangesHash` excludes `[0x00..0x02]`; `Momentum.ChangesHash` includes `[0x03]\|\|addr` sub-patches *with* account `[0x00..0x02]`, excludes momentum top-level `[0x00..0x02]`). |
| **`le_u64` vs `be_u64` Keys** | **`RewardDepositHistory` (`[132] \|\| addr[20] \|\| le_u64(epoch)`)** and **`PillarEpochHistory` (`[0x05] \|\| le_u64(epoch) \|\| name`)** use **Little-Endian `u64` (`to_le_bytes()`)**! **`PillarEpochTerms` (`[0x06] \|\| SHA3_256(name) \|\| be_u64(effective_epoch)`)**, `bridge`, `chain`, `cache`, and `consensus` use **Big-Endian `u64` (`to_be_bytes()`)**. |
| **`ChainCache` Semantics** | `CacheExtractor::delete` writes a **present 0-byte value** (`[0x01]` 1-byte tag in `ChainCache` B+Tree table) shadowing prior heights `< h`, whereas `pop()` and `prune_account_cache` issue physical B+Tree deletes (`NotFound`). |
| **Zenon ABI & PR #339** | Selectors = **FIPS-202 `SHA3-256[0..4]`**; `int` widths `> 64` (`int256`) unpack **unsigned**; dirty padding ignored on scalars/addr/zts/`bytesN` **except `bool`** (strict); `T[N]` of dynamic `string[N]`/`bytes[N]` encodes **inline without outer offset word**; Issue #269 cumulative `decoded <= output.len()` aliasing guard; PR #339 post-DP trailing bytes -> `ErrABDataTrailingBytes`, non-canonical padding -> `ErrABHashInvalid` pre- and post-DP; wrapping mod `2^256` ONLY at `abi::pack` (`U256(n)`). |
| **Crypto & PRNG** | `Sha3_256` (`0x06`) vs `Keccak256` (`0x01`) strict domain separation; Bech32 encode (`1`), decode Bech32 (`1`) + Bech32m (`0x2bc830a3`) + `convert_bits(5,8,pad=true)`; Ed25519 cofactorless RFC 8032 (**NO `"batch"` feature**) + PR #350 (`len(pub)!=32 -> ErrMSignatureInvalid`) + PTLC ZIP-215 & `[8]P != O`; secp256k1 **high-$S$** recovery (`recid 0..=3`, `header.wrapping_sub(31)`); BIP-340 **`verify_raw` 32B digest**; Base64 `\r\n` strip + trailing pad bits; Argon2id `0..7B` salts; `GoRandV1` 607-tap PRNG (`Perm(n)` consumes 1 tap at `i=0`); `RandomState` on all network-reachable maps & randomized 4-word `WyHash64` on internal maps (C6). |
| **Math, PoW & Sporks** | `I512::floor_div` (`Div` toward $-\infty$) in `dp::next_resource_price` vs `trunc_div` (`Quo`) in `pow`; `low_u64` magnitude wraparound; **Height-1 rule** (`is_spork_active(1) == false`); legacy ladder `Htlc -> BridgeAndLiquidity -> Accelerator`; `ReceiverMismatchEnforcementHeight = 10_109_240` (`chain_id == 1` only); `CommunitySporkAddress` windows `[10_109_240, 13_243_712)` & `[14_567_887, 19_791_986)`; `contractReceiveRules >= 14_567_887`; swapped chain-ID verifier sentinels; PR #346 unsigned vs legacy `>= 2^63` PoW; PR #347 `ChangeTssECDSAPubKey` curve check & `<65B` pre-DP vs `65B` post-DP; Issue #271 `EmbeddedRefundSpork`. |

#### Explicit B11 Counterexample Classifications (Consensus-Preserving Parity Rules)
1. **B11 `#1` (Final `.Uint64()` Wraparound):** Preserve Go's low-64-bit magnitude wraparound (`Uint<N>::low_u64()`, `|x| mod 2^64`) at the final `.Uint64()` conversion sites (e.g., PoW target extraction & DP/plasma conversions) — never saturate or reject with `None` where Go truncates mod `2^64`.
2. **B11 `#6` (`EndHash` Validation):** Keep strict `EndHash` validation on consensus point/header boundaries intact (do NOT loosen or skip `EndHash` checks during refactoring).
3. **B11 `#7` (Background Crash Isolation):** Fix ONLY the background-task crash (log & recover cleanly without bringing down the process) — do NOT alter any consensus-visible state transitions or block validity outcomes.
4. **B11 `#2`, `#3`, `#5`, `#8`–`#13` (Unchecked Edge Cases):** Preserve exact `go-zenon/dev` consensus-visible behavior for all unchecked cases (`#2`, `#3`, `#5`, `#8`–`#13`); never "fix" or reject historical/valid inputs where `go-zenon` accepts them!

#### Commit-0 Verification Ledgers & Frozen Tooling Contract (`B9`, `B10`, `C4`, `C5`)
- **Zero-Dep Property Testing (`crates/zenon-testkit`, `L-1`):** Dev-only crate with `0` external and `0` internal dependencies providing deterministic `WyRand` + tape-based shrinking (`Tape`, `Gen`, `check_prop`) so every crate `L0..L9` runs shrunk property tests with 1-command `ZENON_PROP_SEED` reproduction.
- **Phase-0 Mutation Checking (`scripts/mutate_check.py`):** Hardlinked overlay mutation runner (`test/.scratch/overlay-ws/`, unlink + write fresh copy + `+2s` mtime bump, verifying working-tree SHA-256 unchanged) proving tests actively catch injected faults starting in Phase 0.
- **Frozen Code-Only LOC Counter (`scripts/loc_audit.py` + `rustfmt.toml`):** Token-accurate Rust lexer tracking non-test, non-comment, non-blank code lines under frozen `rustfmt.toml` defaults (`edition = "2021"`, `max_width = 100`). The `-50%` code-only LOC goal is a **reported metric only** and NEVER justifies dropping a test, Bend law/mutant, or protocol check.
- **Committed Ledgers Governing Phases 0–8:**
  - [`docs/NUMERIC_BOUNDS.md`](NUMERIC_BOUNDS.md) — all **`173`** real Go `math/big.Int` sites mapped 1:1 to Rust (`26` `u128`/`i128`, `56` `U256`, `20` `I512`, `63` `U512`, `6` `U768`, `2` `WireInt`).
  - [`docs/DEAL_WITH_ERR_LEDGER.md`](DEAL_WITH_ERR_LEDGER.md) — all **`252` core + `41` outer = `293` Go `DealWithErr` sites** mapped semantically to all **`281` Rust v1 `deal_with_err` sites** with unambiguous `StoreError`-kind dispatch (`StoreError::Io | Corrupt -> FatalStore`; `NotFound`/decode/underflow -> `VmRunPanic`) + `7` retained `Supervisor` `catch_unwind` boundaries (Phase 4 gate).
  - [`docs/BUG_CATALOG.md`](BUG_CATALOG.md) — **100%** of `go-zenon@175f3056` non-merge commits (**`773`**: `247` Pass 1 [`189` `^fix(`, `45` `^fix:`, `13` `^Fix`] + `526` Pass 2) + **`24`** `zenon-rs` fixes (`RS-01..RS-24`) = **`797` entries** (**`391 INCLUDE`**, **`406 EXCLUDE`**).
  - [`docs/TEST_MIGRATION_LEDGER.md`](TEST_MIGRATION_LEDGER.md) — complete v1 test inventory across all 14 v1 crates (**`215` files/modules, `1,644` `#[test]`/`#[tokio::test]` functions, `111,409` test LOC** per `scripts/loc_audit.py` [`111,377` inventoried test LOC + `32` `#[cfg(test)]` helper-hook lines], plus `6` fuzzer examples / `7,146` LOC); **NO test may be deleted or weakened without updating its row here and obtaining Fable 5.2 review sign-off**.
  - [`docs/BASELINE_MANIFEST.md`](BASELINE_MANIFEST.md) — pre-Phase-0 Go & v1 benchmark numbers on Apple M5 Max (`18` cores, `48 GiB` RAM, macOS `26.5.1`), frozen archive SHA-256 checksums, and full `h = 14,506,513` mainnet census (`85.56M` keys, `20.89 GiB`).

---

### 8.2 Upgrading `test/bend/` From 4 Suites (`160` Laws) to 11 Phase-Scoped Suites (`307` Laws, `250` Mutants, `48` Overlay Faults)

In `zenon-rs` v1, `test/bend/` covers only 4 rules (`ledger`, `escrow`, `plasma`, `rewards` = `160` laws) and requires building the entire `zenon-node` (`MockZenon`) binary before any trace can execute, while embedding 21 `#[cfg(feature = "bend-faults")]` hooks directly inside `crates/zenon-vm/src/`.

`zenon-rs` v2 upgrades `test/bend/` to `go-zenon-v1`'s complete **11-suite formal verification matrix (`307` universal laws, `250` witnessed mutants, `48` node fault injections)**, verified by **Bend 2.0.40 (`--check-only`) + Lean 4.34.0 BendTT kernel (`--verdict`, zero `@unsafe` / `?TODO`)**:

| # | Bend Rule Suite | Target Layer / Phase | Laws | Witnessed Mutants | Overlay Faults | Core Proven Protocol & Architecture Invariants |
|---:|---|---|---:|---:|---:|---|
| 1 | **`arith_abi`** *(New)* | `L0`–`L2` (Phase 0) | `18` | `12` | `4` | `Uint<N>`/`I512` `floor_div` vs `trunc_div`, `low_u64` wrap, Bech32 `pad=true` 5-to-8 bit conversion, Issue #269 ABI aliasing bound & PR #339 canonical repack |
| 2 | **`storage_overlay`** *(New)* | `L1`/`L4` (Phase 1) | `24` | `16` | `5` | `FlatOverlay` nested `save`/`reset` undo-log & `None` fall-through exactness, lexicographic `ChangesHash` sort, Stage-5 double-buffered `rb_patch` left-inverse across native `Delete`, `ChainCache` 1-byte empty-value baseline prune, 256-shard `commit_tx_id` `HotStateCache` coherence & rewind |
| 3 | **`plasma`** *(Existing)* | `L3`/`L6` (Phase 2/5) | `54` | `37` | `4` | QSR fusion conservation/caps, Submit vs Confirm vs Tick per-address skip (`content_selector.go:325`), PR #346 unsigned/legacy PoW monotonicity, Euclidean `dp::next_resource_price`, `DynamicPlasmaSpork` height-1 & delay gates |
| 4 | **`pool_recency`** *(New)* | `L4` (Phase 2) | `21` | `30` | `3` | `AccountPool` same-height `<` hash replacement (`Batch.head`) spending once, `force_add` keep-later pending preservation & whole-record duplicate no-op of `force_add` (`AccountBlock.EqualBytes()`), a repeat refused by `add` unless it corrects a contract receive's plasma, a contract's block with a `ChangesHash` which no price replaces, intentional strict atomic-batch boundary preservation (`ContractReceive`+descendant pop/rebase, `RS-25`), `AcknowledgementRequirement` canonical-hash & per-spork cache-active freshness (incl. delayed activation & `ack_h >= 2` height-1 cache rule), & `uncommitted_count == 0` IBD fast-path equivalence |
| 5 | **`elections_index`** *(New)* | `L4`/`L5` (Phase 3) | `22` | `17` | `4` | **Master equivalence theorem `delegation_index_matches_full_scan`** across register/revoke/delegate/re-delegate/undelegate/ZNN/same-momentum/reorg unwind, `ElectionAlgorithm` deterministic weight sort + small-group `group_a` sort & per-round re-seed + `GoRandV1` `Perm(n)` `i=0` tap + top-30/reserve split, `Points` strict B11 `#6` `EndHash` continuity + `RS-26` `PointsImpl::delete_momentum` + 0-loop canonical `ElectionManager::epoch_proof_cache`, & **`finality_watermark_clamps_reorg_depth`** (`finalized_height == 0` preserves exact 30-deep cap) |
| 6 | **`ledger`** *(Existing)* | `L6` (Phase 4/5) | `20` | `16` | `3` | Value conservation (`Bal.sum + Sends.pending`), overspend refusal, receive-once, recipient rule, confirmation & monotonic height checks |
| 7 | **`rewards`** *(Existing)* | `L6` (Phase 5) | `53` | `31` | `6` | Zero-lock delegation conservation, epoch snapshot settlement, `<=100` split & `EpochRewardTermsSpork`, Pillar `produced/expected`, Sentinel strict `> 90%` uptime, `max_ep_per_call = 50` post-DP cap, isolated `Collect` |
| 8 | **`escrow`** *(Existing)* | `L6` (Phase 5) | `33` | `17` | `10` | HTLC/PTLC/Stake/Fusion payout-once, non-overlapping expiry windows, pre-DP `Cancel` vs post-DP `Reclaim` (`ErrStakeAlreadyRevoked`), exact status-2 VM rollback refunds (`EmbeddedRefundSpork`) |
| 9 | **`bridge_swap`** *(New)* | `L6` (Phase 5) | `22` | `15` | `2` | Bridge `t`-of-`n` guardian majority fix (post-DP), `TimeChallenge` delay windows, PR #347 `ChangeTssECDSAPubKey` curve/padding rules, `Wrap`/`Unwrap` nonce uniqueness & `Swap` claim-once conservation |
| 10 | **`sync_reorg`** *(New)* | `L2`/`L7` (Phase 6) | `24` | `49` | `4` | **`parallel_preverify_matches_serial`** (exact sentinel error precedence under `PreverifiedFlags`), **`stage4b_changes_hash_matches_serial`** (`C3`: strict lower-height & post-`changesHash` ordering, `>= i` unwind, `AccountBlock.ChangesHash` & all `Content.len() > 0` `Momentum.ChangesHash` mismatches -> non-poisoning `UncommittedBody` [incl. explicit **alternate-valid-signature witness & mutant**], `Content.is_empty()` `Momentum.ChangesHash` -> poisoning `MChangesHashInvalid`), `UncommittedBodyError` anti-poisoning, strict `>` 30-block reorg & prefix `0..i` batch commit, per-peer request budget as go-zenon-v1 `budget.go` has it, relayed momentums and momentums ahead of the clock as in go-zenon-v1 PR #239 |
| 11 | **`selector_rpc`** *(New)* | `L8`/`L9` (Phase 7) | `16` | `10` | `3` | `ContentSelector` all 5 budgets, atomic contract-receive+descendant inclusion, `>` vs `<` hash tie-break polarity, and the JSON-RPC 2.0 batch caps of go-zenon-v1: a batch of more than `1000` elements (`MaxBatchCalls`) is answered with one `-32600` "batch exceeds maximum of 1000 calls" error and nothing executes; answers are accounted against the `25_000_000`-byte budget (`MaxBatchResponseBytes`) per item, and once the total strictly exceeds it the crossing answer is replaced by `-32003`, every later call or invalid element is answered `-32003` **without executing**, and later notifications are dropped (layer-local runners `crates/zenon-pillar/tests/bend_selector_rpc.rs` & `crates/zenon-node/tests/bend_selector_rpc.rs`) |
| **Total** | **11 Suites** | **Layers `L0`–`L9`** | **`307`** | **`250`** | **`48`** | **100% Lean 4.34.0 `--verdict` kernel-checked, `0` `@unsafe`, `0` `?TODO`, 100% mutant & fault catch rate** |

**Overlay-fault allocation (as built).** The per-suite overlay-fault counts above are the as-built ones. All `21` v1 `bend-faults` scenarios were kept with their exact tuples (`3` ledger and `10` escrow verbatim from upstream `go-zenon/dev/test/bend/node_faults.py`; `4` plasma and `4` rewards pinned to `testdata/vectors/bend_plasma_rewards_traces.json`), so `escrow` carries all `10` upstream escrow faults and `rewards` `4 + 2` new ones; the plan's earlier split (`escrow 9`, `rewards 7`) would have meant dropping one upstream escrow fault. The total stays `48`.

#### Atomic Phase-8 Cutover of `bend-faults` From Production Source Into Transient Source-Overlay Mutations (`test/bend/node_faults.py`) — Done in Phase 8 Wave B1
- **Transition Invariant (held):** `crates/zenon-vm/src/bend_faults.rs`, the `--features bend-faults` feature flag in `zenon-vm`/`zenon-node`, and `test/bend/run.sh`'s fault harness stayed intact through Phases 0–7 so `test.yml` and `bend.yml` never broke mid-migration. Phase 8 Wave B1 removed them **atomically** in one change: `bend_faults.rs`, both `bend-faults` features, every `is_fault_armed` branch (the production paths are now exactly the unarmed code), `zenon_node::BEND_FAULTS_COMPILED_IN`, `zenon-app`'s `ensure_no_fault_injection_hooks` refusal, and the `--features bend-faults` CI steps; `node_faults.py`, `run.sh` and both workflows were cut over at the same time. `crates/**` now contain `0` fault hooks (CI greps for `bend-faults|bend_faults|BEND_FAULTS`).
- **How `node_faults.py` Transient Source-Overlay Works Safely in Rust (Hardlink & Mtime Invariant):**
  1. `node_faults.py` records the SHA-256 of every file in the working tree (plus `git status --porcelain`), then materializes a hardlink mirror under `test/bend/.scratch/overlay-ws/` (`scripts/mutate_check.py`'s `sync_hardlink_mirror`; `Cargo.lock` is an independent copy and every cargo call passes `--locked`) with `CARGO_TARGET_DIR` at the shared `test/bend/.scratch/target-faults/` incremental build cache, and runs every distinct target test once on the clean mirror (must pass and arm nothing).
  2. **HARDLINK SAFETY:** before writing any mutated `.rs` file inside `overlay-ws/`, `node_faults.py` **`os.unlink(dst)`s first and creates a brand-new file (`O_CREAT | O_EXCL`, inode checked to differ from the real file) — never writing through a hardlink — and bumps `os.utime` to `now + 2 s`** so Cargo never skips recompilation within 1-second mtime granularity. After each fault the mirror file is restored the same way (unlink + fresh byte-identical copy + mtime bump; re-hardlinking and then bumping the mtime would bump the REAL file's mtime, since a hardlink shares the inode), and the working-tree SHA-256 snapshot is re-checked; any difference aborts the run. At exit, packages built from a mutated or restored copy are `cargo clean -p`'d from `target-faults/` before the mirror is re-hardlinked.
  3. Each of the 48 fault specifications declares `(name, suite, description, rel_path, target_anchor, mutated_replacement, package, test_binary, test_name, expected_match)` (plus optional further anchor/replacement pairs in the same file; every anchor must occur exactly once in the real file, checked without building by `node_faults.py --check`). The replacement injects the bug AND an armed marker that appends `bend-fault-armed: <name>` to `$ZENON_OVERLAY_ARMED_FILE` exactly when the faulty path changes behavior — a file append is safe from any thread, so the marker never races libtest's stdout capture. Mutating one site incrementally rebuilds only the owning crate, its dependents and the target test binary; the test runs alone (`--exact --show-output --test-threads=1`, `BEND_RANDOM=0`) and must FAIL with exactly its own marker and the exact pinned evidence: the `(scenario, node_line, model_line)` `bend-diff:` tuple (+ `bend-check:` regex) for the `21` `bend_laws` faults, or the exact assertion text copied from the real faulted run for the `27` faults in the layer-local runners (`bend_arith_abi` in `zenon-common`/`zenon-abi`, `bend_storage_overlay`, `bend_pool_recency`, `bend_elections_index`, `bend_rewards`, `bend_bridge_swap`, `bend_sync_reorg`, `bend_selector_rpc` in `zenon-pillar`/`zenon-node`). The full list is in `docs/BEND_LAWS.md` §4.
  4. **100% `run.sh` Backward Compatibility:** `crates/zenon-node/tests/bend_laws.rs` retains all 10 `NODE_TESTS` and 8 `EXHAUSTIVE_TESTS` names and the exact `--show-output` markers (`bend-diff:`, `bend-check:`, `bend-unreadable:`, `bend-fault-armed:` — now copied from `$ZENON_OVERLAY_ARMED_FILE` by its main-thread `ArmedMarkerGuard` — and `exhaustive:`). `run.sh` Step 4 additionally runs the 13 layer-local runners, and Step 5 runs `node_faults.py --check` and `--run` (`48/48 caught`).

---

### 8.3 The 5-Gate Phase & Release Acceptance Protocol (+ 12 Fuzz Targets)

Under accepted topological bottom-up migration (**`D4 = Option E-A`**) on branch `refactor/v2-architecture`, **Phases `0..6` enforce Gates 1–3 across the migrated crate prefix `L0..Lk`** (`PHASE_CRATES` in `.github/workflows/{test,bend}.yml`: `cargo check/clippy/test --locked -p <crate>` for every crate in `L0..Lk`, `scripts/check_dag.py`, `scripts/mutate_check.py`, `NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh`, plus layer-local Bend trace runners), **Phase 5 gates end-to-end execution via the Headless Replay Harness (`L0–L6.5`)**, **Phase 7 restores full `--workspace`**, and **Phase 8 enforces all 5 Gates + atomic `bend_faults.rs`/`rust-libp2p` removal**:

1. **Gate 1 — Build, Lint, Strict DAG & Dependency Budget:**
   - `cargo fmt --all -- --check` (using frozen `rustfmt.toml`)
   - Phases `0..6`: `cargo clippy --locked -p <migrated_L0..Lk> --all-targets -- -D warnings`; Phases `7..8`: `cargo clippy --locked --workspace --all-targets -- -D warnings`
   - `python3 scripts/check_dag.py` (`cargo metadata --no-deps` strict `rank(dep) < rank(crate)` across prod **and** dev deps; verifies `zenon-testkit` is dev-only with 0 external/internal deps; in Phase 8 asserts `15` direct `[workspace.dependencies]`, `Cargo.lock` external crate count `<= 75` (`73` as built, `-84%` vs Commit 0's `459`; the original `<= 60` / `~56` target is unreachable with the 15 locked crates, §7.2), and **`0` duplicate crate versions**; GitHub Actions full-SHA pin check).
   - `python3 scripts/loc_audit.py` + `docs/TEST_MIGRATION_LEDGER.md` updated & Fable 5.2 xHigh signed off on every commit.
2. **Gate 2 — Differential Golden-Vector, Property (`zenon-testkit`) & Fuzz Parity:**
   - Phases `0..6`: `cargo test --locked -p <migrated_L0..Lk>` + `python3 scripts/mutate_check.py`; Phases `7..8`: `cargo test --locked --workspace` (all 13 `testdata/vectors/*.json` suites from `tools/go-oracle/` with `0` `#[ignore]` tests).
   - **12 `cargo-fuzz` / `zenon-testkit` property targets** (`protowire_nom`, `rlp_nom`, `json_nom`, `zenon_abi`, `bech32_base64`, `uint_div`, `patch_dump`, `state_backend_ops`, `http_ws_rpc`, `rlpx_frame`, `noise_yamux`, `preverify_equiv`).
3. **Gate 3 — Formal Verification (`test/bend/run.sh`):**
   - Bend 2.0.40 `--check-only` + Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK` across all unlocked suites up to `307` laws), `100%` of `250` witnessed mutants `caught`, layer-local trace runners in Phases `0..6`, and full `48` source-overlay node faults + sharded `DEPTH=4 SHARDS=6` exhaustive search in Phase 8.
4. **Gate 4 — `SIGKILL` Crash-Durability Chaos & Deterministic Offline Archive Replay (`Phase 1` + `Phase 5` + `Phase 8`):**
   - **Phase 1 Exit Gate (`B4 + C5`):** Standalone `zenon-store` tip-scale replay & `SIGKILL` store chaos over `docs/BASELINE_MANIFEST.md` key traces at `256` / `1024` / `4096` batch sizes (64 MiB cap).
   - **Phase 5 Exit Gate:** **Headless Replay Harness (`L0–L6.5`)** replaying `docs/BASELINE_MANIFEST.md` archives (`alphanet_archive.bin` + `dense_stress_archive.bin`) without P2P/RPC and asserting **100% identical `Momentum.Hash` and `Momentum.ChangesHash` at every single height**!
   - **Phase 8 Full `znnd` Gate:** Subprocess `SIGKILL` chaos (`kill -9` mid-Stage-5 flush -> restart -> `0` lost committed momentums, `nom == cache == consensus` frontier equality) + **Tier 2a & Tier 2b offline replay pass-line floors** (§1.1 & `docs/BASELINE_MANIFEST.md`).
5. **Gate 5 — 3-Way Interop, 6-Node `mixed-testnet-fuzzer` & Tier-3 Sync Benchmark (Phase 8):**
   - 3-way live post-`Libp2pSpork` interop (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`, secp256k1 + Ed25519 identities) signed off prior to evicting `libp2p`/`libp2p-stream`.
   - 6-node cluster (`2 go-zenon/dev + 2 go-zenon-v1 + 2 zenon-rs v2` + cold syncers + rogue `/znn/eth/1` peer) passing all 10 adversarial phases (DevP2P -> live `Libp2pSpork` cutover, Dynamic Plasma v1->v2, all 12 contracts, 240 ABI mutations, double-spend races, rogue wire attacks, `SIGKILL` recovery, 3v3 partition reorgs, cold sync, unknown-spork halt at `enforcementHeight - 1`).
   - **Tier 3 Sync Gate:** Local deterministic peer-set sync `>= 10,000 mom/s` sustained (`0` diffs) + public Alphanet Genesis-to-Tip run reported.

---

## 9. Phased Implementation Roadmap (Commit 0 + Phases 0–8)

Following Accepted Decision **`D4 = Option E-A` (`spec/10` Bun Lesson #1)**, implementation proceeds strictly bottom-up (`Commit 0`, then `L0 -> L9.5` across **9 phase-gated PRs `Phases 0–8`**) on branch `refactor/v2-architecture`, with **per-commit Fable 5.2 xHigh adversarial review sign-off**. **Mechanical `Cargo.toml` Rule:** Each migrated crate drops superseded 3rd-party dependencies from its own `crates/<name>/Cargo.toml` in its phase, while root `[workspace.dependencies]` deletes each external crate **in the exact phase where its LAST consumer crate is migrated** (keeping `libp2p` + `libp2p-stream` until Phase 8 3-way interop sign-off!) — driving the locked trajectory **`53 (C0) -> 47 (P0) -> 48 (P1) -> 48 (P2) -> 47 (P3) -> 47 (P4) -> 45 (P5) -> 43 (P6) -> 17 (P7) -> 15 (P8)`** while keeping `cargo metadata` valid at every commit!

```mermaid
flowchart LR
    C0["Commit 0: Ledgers, zenon-testkit, Scripts, rustfmt.toml, Baseline & CI"]
    P0["Phase 0 (L0-L2): Uint<N>/Int<N>/WireInt, RLP in L0, Codecs, C6, Wallet"]
    P1["Phase 1 (L1): zenon-store, commit_tx_id, HotStateCache C1, Stage-5 Flusher & Tip-Scale Gate"]
    P2["Phase 2 (L3-L4): zenon-pow & zenon-chain (O(1) Indexes, IBD Fast-Path, Coalesced Cache)"]
    P3["Phase 3 (L5): zenon-consensus (DelegationIndex, Concrete SealVerifier, FinalityWatermark=0)"]
    P4["Phase 4 (L6a): 3-Way ExecError, DEAL_WITH_ERR_LEDGER, 7 catch_unwind & Ordered Verifier"]
    P5["Phase 5 (L6b-L6.5): Typestate VmContext, Immutable ValidateSendBlock, 12 Contracts, Genesis & Headless Replay Gate"]
    P6["Phase 6 (L2/L7): P2P-A (+ rust-libp2p ref) & Stages 1-5 + 4b Pipeline"]
    P7["Phase 7 (L8-L9.5): Pillar Selector, Minimal HTTP/WS RPC, FFI & MockNode (Full Workspace)"]
    P8["Phase 8 (All): Atomic bend_faults Overlay Cutover, 3-Way Interop -> Evict rust-libp2p, Docs & 5-Gate Release"]

    C0 --> P0 --> P1 --> P2 --> P3 --> P4 --> P5 --> P6 --> P7 --> P8
```

### As-Built Status (Commit 0 + Phases 0–8)

| Step | Commit | Direct deps | Status |
|---|---|---:|---|
| Commit 0 | `6862402` | `53` | Done — ledgers, `zenon-testkit`, scripts, `rustfmt.toml`, baselines, prefix-gated CI |
| Phase 0 (`L0`–`L2`) | `47b5013` (0a), `a56be79` (0b) | `47` | Done — Bend Suite #1 `arith_abi` |
| Phase 1 (`zenon-store`) | `786cdc7` (1a), `3cf88dc` (1b), `68b5c33` (1c) | `48` | Done — tip-scale exit gate passed, Bend Suite #2 `storage_overlay` |
| Phase 2 (`L3`–`L4`) | `606cb1f` (2a), `276ed9e` (2b) | `48` | Done — Bend Suites #3 `plasma` (Rust law tests) & #4 `pool_recency` |
| Phase 3 (`L5`) | `c7f13d5` | `47` | Done — Bend Suite #5 `elections_index` |
| Phase 4 (`L6a`) | `53f0517` | `47` | Done — `deal_with_err` deleted, Bend `bend_ledger` runner |
| Phase 5 (`L6b`–`L6.5`) | `0e26d2a` | `45` | Done — headless replay gate (`0/0` diffs), Bend Suite #9 `bridge_swap` |
| Phase 6 (`L2`/`L7`) | `b0abdaf` | `43` | Done — P2P-A + live Stages 2–5, Bend Suite #10 `sync_reorg` |
| Phase 7 (`L8`–`L9.5`) | `8e689e3` | `17` | Done — full workspace restored, Bend Suite #11 `selector_rpc` |
| Phase 8 Wave A | working tree (on `8e689e3`) | `15` | Done, pending review — 3-way interop sign-off, P2P-A sole post-spork backend, `libp2p`/`libp2p-stream` evicted, `Cargo.lock` `73` external / `0` duplicates |
| Phase 8 Wave B1 | working tree (on `8e689e3`) | `15` | Done, pending review — `bend-faults` deleted from `crates/**`, `48` transient source-overlay faults (`48/48 caught`), `check_dag.py --phase 8` (`15 <= 15`, `73 <= 75`, `0` duplicates), `scripts/mutations/p8.json`, CI (`PHASE_NUM=8`) and docs/website synced |
| Phase 8 Wave B2 (release gates 3–5) | working tree (on `8e689e3`) | `15` | Gates run, pending review, open items below — numbers in `docs/BASELINE_MANIFEST.md` §8. **Gate 3:** Steps 0–5 green (`302` laws `--check-only` + Lean 4.34.0 `--verdict`, `208/208` mutants, `10/10` + `13/13` node runners, `48/48` overlay faults); Step 6 `DEPTH=4 SHARDS=6`: `70,308` sequences clean in 7 of 8 tests, `exhaustive_rewards` `28/4,680` differ (open: the `rewards` model settles from an end-of-epoch snapshot where go-zenon averages per election tick; the node matches go-zenon, `tests/pillar_epoch_parity.rs`). **Gate 4:** Tier 2a `15,303.6 mom/s` (PASS, `38.2x` Go / `21.0x` v1), Tier 2b `1,981.7 mom/s` (FAIL vs `8,000`), `0/0` diffs; `17` release-`znnd` `SIGKILL` cycles clean. **Gate 5:** both mixed fuzzers (3 Go + 3 Rust; 2 go-zenon + 2 go-zenon-v1 + 2 zenon-rs) covered all 10 phases with `0` chain splits; open: transient read of a rejected momentum at the unknown-spork boundary (`rs1`, no split) and go-zenon-side harness liveness timeouts; Tier 3 P2P-A 2-seed `12,239 mom/s` (PASS). `RS-27` fixed (genesis-record re-read stall, Tier 2a `~11.4k -> ~15.4k`) |

### Detailed Work-Package Breakdown by Phase

| Phase | Layer & Migrated Crate Prefix | Key Engineering Deliverables | Root `[workspace.dependencies]` Evictions *(Locked `53 -> 15` Trajectory!)* | Phase Gate (`L0..Lk` Prefix -> Full Workspace in P7) |
|---|---|---|---|---|
| **Commit 0**<br>*Foundation Ledgers, Tooling & Baseline* | Repo-wide foundation (`L-1`: `crates/zenon-testkit`) | 1. Commit all 5 ledgers (`docs/NUMERIC_BOUNDS.md`, `docs/DEAL_WITH_ERR_LEDGER.md`, `docs/BUG_CATALOG.md`, `docs/TEST_MIGRATION_LEDGER.md`, `docs/BASELINE_MANIFEST.md`) & update `ARCHITECTURE_UPGRADE_PLAN.md`, `AGENTS.md`, `PORTING.md`.<br>2. Add zero-dep `crates/zenon-testkit` (`L-1`, tape-based shrinking property harness), `rustfmt.toml`, `scripts/{loc_audit,check_dag,mutate_check}.py`, and `refactor/**` prefix-gated CI in `.github/workflows/{test,bend}.yml`. | **`0` (`53 -> 53`)** (`zenon-testkit` adds `0` external deps!) | Full `--workspace` green (`PHASE_CRATES=""`), `check_dag.py` exit 0, `mutate_check.py` self-test green, `cargo fmt --check`, Bend proofs + 101 mutants green |
| **Phase 0**<br>*Foundation, Math & Codecs* | `L0`–`L2`: `zenon-common`, `zenon-abi`, `zenon-nom`, `zenon-wallet` *(+ dead-dep trim in `node`/`app`; `zenon-common::db` kept until Phase 1)* | 1. Delete 0-import `tower`/`tower-http` lines from `zenon-node/Cargo.toml` & dead `clap` fns from `zenon-app`.<br>2. Implement const-generic `Uint<N>`/`Int<N>` (`U256`/`U512`/`U768`/`I512`) + `WireInt` (`trunc_div` vs `floor_div`, `low_u64`), `[u8; 306]`/`[u8; 176]` stack `ComputeHash`, cached `rlp_len`/`proto_len` invalidated to `0` on any mutation.<br>3. Implement `protowire`, **canonical RLP in `zenon-common::rlp` (`L0`)**, Bech32/Bech32m (`pad=true`), `hex`, Go `base64`, `ripemd160`, `blake2b`, `bip39`, 7 ASCII validators, `std::sync` wrappers, `CancellationToken`, `TaskGroup`, `LruMap`, **zero-`unsafe` 16-slot `RwLock<Arc<T>>` `AtomicView`**, **`sync_channel(4096)` `ChannelLogger`**, `DirLock`, `define_error!`, and **C6 hash flooding defense** (`RandomState` + 4-word randomized `WyHash64` + `secret[1]` regression test).<br>4. Pin `sha3` `features = ["asm"]`, `aes-gcm` `default-features = false, features = ["aes", "alloc"]`, `ed25519-dalek = "2"` (NO `"batch"`, NO `"rand_core"`). | **Net `-6` (`53 -> 47`)**: `-7` (`prost-build` [0 users], `tower` & `tower-http` [0 `.rs` imports], `clap` [dead `app` fns], `argon2` [`wallet`], `blake2` [`common`], `bech32` [`common`]) `+1` (`getrandom`) | `cargo test -p {zenon-testkit,zenon-common,zenon-abi,zenon-nom,zenon-wallet}` + golden vectors + `mutate_check.py` + layer-local **Bend Suite #1: `arith_abi` (`18` laws, `12` mutants)** |
| **Phase 1**<br>*`zenon-store`, Stage-5 Flusher & Tip-Scale Exit Gate* | `L1`: new `crates/zenon-store` (retiring `zenon-common::db`) | 1. Build `HeightLog` (`256 MiB` segments + `16B/h` index, `1.0x` amp, `O(1)` `pread`/`ftruncate`) and `AtomicSnapFile`.<br>2. Build unified 5-table `RedbEngine` (`redb 5.0.1`, Accepted `D1 = S-B`) persisting monotonic **`commit_tx_id: u64` in `NomMeta`** (`C1`), native `NomState` deletes + 1-byte `ChainCache` `PreserveEmptyValues` tag.<br>3. Build `FlatOverlay` (`Option<ValueSpan>` + `None` fall-through on `get()` + reverse `undo_log`), **256-shard `HotStateCache` (`C1` single-writer + all-256-shard `committed_tx_id` bump + prefetcher `snap_tx_id` guard + reader `T == committed_tx_id` rule)**, and **Stage-5 double-buffered FIFO flusher (`B3`: `B_staging` + 1 in-flight `B_frozen`, `64 MiB` cap, unified triggers, 4 drain barriers, atomic boundary swap)**.<br>4. **Phase 1 Tip-Scale Exit Gate (`B4 + C5`):** Replay tip-scale traces from `docs/BASELINE_MANIFEST.md` through `zenon-store` at `256` / `1024` / `4096` (64 MiB cap) to empirically decide write-once hash-index placement and lock cache & batch sizes. | **`+1` (`47 -> 48`: `+redb`)** *(Note: `fjall` stays in root `Cargo.toml` until its final consumer `zenon-node` migrates in Phase 7!)* | `cargo test -p zenon-store` + `patch_db.json` vectors + `SIGKILL` store chaos + **Tip-Scale Exit Gate report** + layer-local **Bend Suite #2: `storage_overlay` (`24` laws, `16` mutants)** |
| **Phase 2**<br>*PoW, Chain, Pools & O(1) Indexes* | `L3`–`L4`: `zenon-pow`, `zenon-chain` | 1. Port `zenon-pow` & `DynamicPlasma` onto `Uint<N>`/`I512` (`floor_div` vs `u128`/`i128` PoW; `add_chain_plasma` wide signed sum magnitude); remove `zenon-wallet` from `zenon-pow`.<br>2. Rewire `MomentumStore`, `AccountStore`, `Mailbox`, `ChainCache` (`add_coalesced_batch` + `16,384` `last_plasma` LRU) onto `zenon-store` (`0` `Arc<dyn Db>`).<br>3. Build O(1) **`SporkIndex`**, **`TimestampIndex`**, and **`DelegationIndex`** (`512`-height undo ring).<br>4. Upgrade `AccountPool` (`ap_mu` rank `L4`, `RandomState` maps, `uncommitted_count == 0` IBD fast-path, `StableAccountView`, explicit batch IDs). | **`0` (`48 -> 48`)**: per-crate manifest evictions from `zenon-pow` & `zenon-chain` (`48` root deps) | `cargo test -p {zenon-pow,zenon-chain}` + `pow_dp.json`, `chain.json` + layer-local **Bend Suites #3 (`plasma`) & #4 (`pool_recency`: `21` laws, `23` mutants)** |
| **Phase 3**<br>*Consensus & Concrete Boundaries* | `L5`: `zenon-consensus` | 1. Wire `ElectionManager`, `Points`, and `ConsensusApi` (`get_pillar_delegations_by_epoch` `0`-loop lookup via proof-hash-verified canonical `ElectionManager::epoch_proof_cache`!) to ABA-proof `HashHeight`-guarded `DelegationIndex` & `TimestampIndex` and `zenon-store` `Consensus` table (`3 x 2,016` sharded LRUs, rank `L5`).<br>2. Wire `TaskGroup`-owned `CancellationToken` OS worker thread (`stop()` always joins; B11 `#7` panic isolation); retain `GoRandV1` (`Perm(n)` `i=0` tap) & B11 `#6` `EndHash` validation.<br>3. Implement concrete **`SealVerifier`** (no speculative Narwhal traits!) and test default-`0` **`FinalityWatermark`** `AtomicU64` leaving the 30-deep reorg cap at `chain_bridge.rs:51` unchanged. | **`-1` (`48 -> 47`: `-prost` — `consensus` was last of `[common, nom, chain, consensus]`!)** | `cargo test -p zenon-consensus` + `consensus.json` + layer-local **Bend Suite #5: `elections_index` (`22` laws, `17` mutants)** |
| **Phase 4**<br>*3-Way `ExecError`, `DEAL_WITH_ERR_LEDGER` & Verifier* | `L6a`: `zenon-abi` (defs), `zenon-vm::verifier` | 1. **Gated on `docs/DEAL_WITH_ERR_LEDGER.md`:** Resolve all 252 Go `DealWithErr` sites onto **3-way `ExecError`** (`Revert(VmError)` / `VmRunPanic(String)` / `FatalStore(StoreError)`), delete `deal_with_err`, and **retain 1 defense-in-depth `catch_unwind` at each of the 7 `Supervisor` entry points -> `VmRunPanic` + error log (NEVER `Revert`)** (`B1 + C2`).<br>2. Port `AccountBlockVerifier` & `MomentumVerifier` onto `StateView`, `SporkIndex`, `Uint<N>`/`WireInt`, and optional `PreverifiedMomentum` bit consultation (removing `zenon-wallet` from `zenon-vm`; preserving swapped chain-ID sentinels, PR #346, PR #350, height gates). | **`0` (`47 -> 47`)**: `deal_with_err` deleted (`47` root deps) | Verifier unit/oracle suites + 100% `DEAL_WITH_ERR_LEDGER.md` audit + layer-local **Bend Suite #6: `ledger` (`20` laws, `16` mutants)** |
| **Phase 5**<br>*Zero-Alloc VM, 12 Contracts, Genesis & Headless Replay Exit Gate* | `L6b`–`L6.5`: `zenon-vm`, `zenon-genesis` | 1. Replace `AccountVmContextImpl` with typestate `UserVmCtx` / `EmbeddedVmCtx` / `PlasmaVmCtx` / `GenesisVmCtx` over `FlatOverlay`. **KEEP `zenon-vm/src/bend_faults.rs` intact until Phase 8!**<br>2. Refactor all 84 `EmbeddedMethod::validate_send_block` fns to take **immutable `&AccountBlock`** returning `CalldataCheck` (PR #339 parity with `0` clones/mutations).<br>3. Port all 12 embedded contracts to `U256`/`U512`/`U768`/`I512` (wrapping mod `2^256` ONLY at `abi::pack`; overflow -> `VmRunPanic`) & fallible storage.<br>4. Make `zenon-genesis` zero-clone (`&Momentum`), validate via `WireInt` (`check_genesis` rejects `None`/negative/`> 2^256-1`), drop `zenon-wallet` dep.<br>5. **Phase 5 Exit Gate:** Run **Headless Replay Harness (`L0–L6.5`)** over `docs/BASELINE_MANIFEST.md` archives asserting 100% `Momentum.Hash` & `Momentum.ChangesHash` parity per height! | **`-2` (`47 -> 45`: `-ripemd` `[common, vm]`, `-regex` `[abi, wallet, vm]`)** | `cargo test -p {zenon-vm,zenon-genesis}` + `vm_scenarios.json`, `genesis.json` + **Headless Replay Harness (`L0–L6.5`)** + layer-local **Bend Suites #7 (`rewards`), #8 (`escrow`), #9 (`bridge_swap`: `22` laws, `15` mutants)** |
| **Phase 6**<br>*P2P-A (+ `rust-libp2p` Interop Ref) & Stages 1–5 + 4b Pipeline* | `L2` & `L7`: `zenon-p2p`, `zenon-protocol` | 1. Unify `ProtoRw` (delete `wstart`/`werr`), single-task full-duplex `StreamDriver` (eliminating `rust-yamux 0.13.10` lost wake-up), remove `zenon-abi` dep from `zenon-p2p` (RLP in `L0`), migrate `NodeDb`/`PeerDb` to coalesced `AtomicSnapFile`, add event-driven `SwitcherServer::notify_activation()` hook (wired by `zenon-node` in Phase 7; stop legacy outside `p2p_mu`), enforce `RandomState` on all peer maps (C6).<br>2. Implement & harden **`D2 = P2P-A`** (`Multistream 1.0 + Noise XX [canonical secp256k1 & Ed25519 peer IDs; ChaCha20-Poly1305 passing RFC 8439 + vendored 325-case Wycheproof] + Yamux [256 KiB flow control, 256 stream cap, bounded queues] + /znn/kad/1.0.0 + /znn/eth/1`), **retaining `rust-libp2p` as the active `SwitcherServer` backend until Phase 8** for 3-way interop.<br>3. Delete `GoError`/`Sentinel` (`error.rs`); wire **Stage 2 (`PreverifyPool`) -> Stage 3 (`PrefetchPool`) -> Stage 4 (`ChainBridgeImpl::insert_preverified_chain`) -> Stage 5 idle `drain_storage()`** live in `ProtocolManager::insert_from_download` & `sync.rs`, while landing & Lean-verifying Stage-1 `WindowedFetcherCoordinator`/`BodyAssemblyRing` and `Stage4bBatchTracker` components for live transport cutover in **Phase 7/8** (`VmRunPanic` excluded from `rejected_candidates` & quarantine). | **`-2` (`45 -> 43`: `-arc-swap`, `-socket2`)**; trim `tokio` to **7 prod features** (`["rt-multi-thread", "net", "time", "sync", "signal", "io-util", "macros"]`; `"test-util"` dev-only); **`libp2p`+`libp2p-stream` retained until Phase 8!** | `cargo test -p {zenon-p2p,zenon-protocol}` + `p6.json` + RFC 8439/vendored Wycheproof + Yamux `256 KiB` & `FIND_NODE` + **in-process `P2P-A <-> rust-libp2p` interop** + layer-local **Bend Suite #10: `sync_reorg` (`19` laws, `14` mutants)** |
| **Phase 7**<br>*Pillar, Minimal HTTP/WS RPC, FFI & `MockNode`* | `L8`–`L9.5`: `zenon-pillar`, `zenon-node`, `zenon-app` *(Full 15+1 Crate Workspace Restored!)* | 1. Upgrade `PillarWorker` (Stage-5 drain barrier before produce) & zero-copy `Arc<AccountBlock>` K-way max-heap `ContentSelector` (`>` vs `<` tie-break, 5 budgets, mutation-invalidated cached wire lens).<br>2. Share single `Arc<Supervisor>`; fix `ConsensusCache` cold-start bug; wire `SwitcherServer::notify_activation()` to `zenon-node`'s `Chain` spork listener; update `legacy_db::check_data_dir` for LevelDB + `fjall`; cut over Stage-1 `WindowedFetcherCoordinator` / Stage-4b `Stage4bBatchTracker` (or finish in Phase 8 alongside P2P-A).<br>3. Replace 7.1k-LOC `axum`/`tokio-tungstenite`/`reqwest` RPC stack with ~970-LOC minimal `tokio` HTTP/1.1 + RFC 6455 WS transport + lock-free `FrontierView` RPC dispatch (`5s` graceful stop drain before Stage-5 drain & DB close) + ~120-LOC platform `osInfo`.<br>4. Enforce `libznn` no-`exit` FFI safety; replace `MockZenonImpl` log-scraping/double-exec with typed `ExecutionReceipt` `MockNode`. | **`-26` evictions (`43 -> 17`)**: `bip39`, `rand`, `hex`, `base64`, `alloy-rlp`, `num-bigint`, `num-traits`, `num-integer`, `bytes`, `fjall` [`-66` lockfile], `tokio-util`, `futures`, `parking_lot`, `lru`, `axum`, `tokio-tungstenite`, `reqwest`, `thiserror`, `anyhow`, `tracing`, `tracing-subscriber`, `fs2`, `flate2`, `sysinfo`, `url`, `tempfile` (`15` final + `libp2p`/`libp2p-stream` held for Phase 8 3-way interop) | **Full `cargo test --locked --workspace`** (`PHASE_CRATES=""`), `protocol_mock_tests`, `chain_tests`, `verifier_context_test` + **Bend Suite #11: `selector_rpc` (`16` laws, `10` mutants)** |
| **Phase 8**<br>*Atomic Overlay Cutover, 3-Way Interop -> `rust-libp2p` Removal, Docs & 5-Gate Release* | `crates/zenon-vm`, `crates/zenon-p2p`, `test/bend/`, `docs/`, `website/`, CI | 1. Complete **3-way live post-`Libp2pSpork` interop sign-off (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`)**, cut `SwitcherServer` over to `P2P-A` (`crate::modern`) as sole post-spork backend (plus Stage-1/Stage-4b pipeline cutover if not finalized in Phase 7), then **evict `libp2p` & `libp2p-stream`** (`-251` lockfile crates).<br>2. **Atomic `bend-faults` Cutover:** Delete `crates/zenon-vm/src/bend_faults.rs` + `--features bend-faults` from `zenon-vm`/`zenon-node`/`test.yml` and upgrade `test/bend/node_faults.py` + `run.sh` to transient source-overlay mutation (`48` faults across 11 suites; unlink + write fresh copy + `+2s` mtime bump; `0` fault hooks in `crates/**`).<br>3. Sync `PORTING.md`, `OWNERSHIP.tsv`, `AGENTS.md`, `docs/BEND_LAWS.md`, `docs/MIXED_TESTNET_FUZZING.md`, and `website/docs/*` (`npm run typecheck && npm run build`).<br>4. Execute full **5-Gate Release Protocol** & verify Tier 1 / 2a / 2b / 3 pass-line floors against `docs/BASELINE_MANIFEST.md`. | **`-2` final evictions (`17 -> 15`: `-libp2p`, `-libp2p-stream`)** -> Lockfile audited & frozen (**`15` direct deps, `73` external lockfile crates [budget `<= 75`], `0` duplicates**; `cargo audit` + `check_dag.py` enforced in CI) | **All 5 Gates Green:** `302` Bend laws (`--verdict`), `208` mutants, `48` overlay faults, `SIGKILL` chaos, 3-way 6-node fuzzer, Tier 1/2a/2b/3 pass-line floors met |

---

### Risk Register & Operational Mitigations

| Risk Area | Failure Mode if Mishandled | Concrete Mitigation Built Into This Plan |
|---|---|---|
| **On-Disk Format Upgrade (`v1 fjall -> v2 zenon-store`) & Tip-Scale Write Amp (`B4 + C5`)** | Operator starts `znnd` v2 against a Go LevelDB or `fjall` `--data` dir, OR write-once random-hash keys (`28.14M` keys = `49.75%` of frontier at `h=14.51M`: `0x01`/`0x05`/`0x09`/`0x03\|\|0x01`/`0x03\|\|0x06`/`0x04\|\|0x04`/`0x04\|\|0x06`) amplify `redb` CoW splits | `legacy_db::check_data_dir` rejects LevelDB/`fjall` markers at Step 1 of `Node::start()`; **Phase 1 Tip-Scale Exit Gate** empirically benchmarks `zenon-store` against real Alphanet traces (`kv_trace_alphanet.bin`, `docs/BASELINE_MANIFEST.md`) at `256`/`1024`/`4096` (64 MiB cap) before Phase 2 to lock table layout, cache size, and batch size. |
| **Cache / Snapshot Coherence Under Stage-5 Async Flush (`C1 + B3`)** | Readers on `FrontierView(T)` observe post-commit/post-`pop()` `HotStateCache` mutations, or Stage-3 prefetcher overwrites fresh entries with stale snapshot reads | Monotonic `commit_tx_id: u64` persisted in `NomMeta` (never height!); single writer (Stage-5 flusher on commit, Stage 4 only on `pop()` post-drain); every commit/`pop()` bumps `committed_tx_id` across **all 256 shards**; readers consult shard ONLY when `shard.committed_tx_id == T`; prefetch fills discarded unless `snap_tx_id == shard.committed_tx_id`; Stage 4 swaps `B_frozen` + base snapshot atomically at momentum boundary. |
| **Subtle Numeric Overflow or `Div` vs `Quo` Drift (`B5`)** | Reward multiplication overflows 256/512 bits, or `dp::next_resource_price` uses `trunc_div` instead of `floor_div`, or `LiquidityStake` fails instead of wrapping at `abi::pack` | Site-by-site proof table in `docs/NUMERIC_BOUNDS.md`; const-generic `Uint<N>`/`Int<N>` (`U256`/`U512`/`U768`/`I512`, no `std::ops::Div` trait!) + `WireInt`; wrapping mod `2^256` ONLY at `abi::pack`; unexpected overflow -> `ExecError::VmRunPanic` (never `Revert`); verified by `pow_dp.json`, `vm_scenarios.json`, and Bend `arith_abi`/`plasma`/`rewards`. |
| **Stage-2 Pre-Verify & Stage-4b Off-Thread `ChangesHash` Error-Order Drift (`B7 + C3`)** | Early rejection or async `ChangesHash` verdict masks an earlier sentinel error, corrupts quarantine/poisoning, or leaks uncommitted index mutations | Stage 2 never rejects (`BlockPreverifyBits`); Stage 4b enforces strict lower-height (`< j`) and post-`changesHash` ordering and discards `B_staging` + unwinds in-RAM indexes for `>= i` on mismatch (proven by Bend `sync_reorg` laws + `preverify_equiv` fuzz target). |
| **Post-`Libp2pSpork` Interop (`P2P-A`) & Hash Flooding (`C6`)** | Yamux `256 KiB` deadlock, `FIND_NODE` / Ed25519 Noise XX mismatch, or WyHash `secret[1]` collision DoS from adversarial peers | `rust-libp2p` retained through Phase 7 for 3-way live interop (`P2P-A <-> rust-libp2p <-> go-zenon`/`go-zenon-v1`) + full RFC 8439 & Wycheproof vectors on `ChaCha20-Poly1305` + `RandomState` on ALL peer-keyed maps & 4-word randomized `WyHash64` on internal maps (`secret[1]` regression test). |
| **Mid-Batch Unknown Spork, `VmRunPanic`, or `SIGKILL` Power Loss (`B1 + C2 + B3`)** | Batch commits across an unimplemented spork, `VmRunPanic` wrongly emits status-2 block or poisons `rejected_candidates`, or `kill -9` loses committed momentums | Per-height `spork_index.all_enforced_implemented(h)` drains Stage 5 at `enforcement_height - 1`; 3-way `ExecError` + retained 7 `Supervisor` `catch_unwind` boundaries isolate `VmRunPanic` (`sidechain_rejection.go:128`); dual-superblock `redb` `fdatasync` + `HeightLog::reconcile_to(btree_frontier)` verified by Gate 4 `SIGKILL` chaos. |
