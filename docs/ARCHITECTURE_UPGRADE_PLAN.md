# `zenon-rs` v2 Architecture Upgrade Specification & Implementation Plan

- **Baseline Reference:** `github.com/zenon-network/go-zenon` (`dev`, commit `175f30560fa7347880f0c98cabb1ad27ba849f06`, Go 1.26) & `zenon-rs` v1 (`main`, commit `0ebd972`, Rust 1.90, 14 workspace crates, `222,087` `.rs` LOC)
- **Architectural Target:** `zenon-rs` v2 — First-Principles Systems Re-Architecture Incorporating All `go-zenon-v1` Innovations + Purpose-Built Pure-Rust Storage (`zenon-store`: `HeightLog` + `AtomicSnapFile` + `redb 5.0` CoW B+Tree) + Wire-Exact Hand-Rolled Post-`Libp2pSpork` P2P + Ruthless 3rd-Party Dependency Purge (**`53 -> 15` direct workspace dependencies**; **`459 -> ~56` external crates in `Cargo.lock` (`0` duplicates, `-88%`)**)
- **Accepted ADR Baseline (`§2`):** **`D1 = S-B` (`redb 5.0`)**, **`D2 = P2P-A` (Hand-Rolled `Noise XX + Yamux + Kad + /znn/eth/1`)**, **`D3 = C-A` (`11` RustCrypto/CSPRNG Crates)**, **`D4 = E-A` (Bottom-Up Phases 0–8)** — **ALL ACCEPTED**
- **Consensus & Wire Contract:** **100% Byte-for-Byte Consensus, Wire (RLP / Protobuf / JSON-RPC), Crypto, Spork, and Formal Bend 2.0.40 Parity** (`0` consensus divergences from `go-zenon/dev` and `go-zenon-v1`)

---

## Table of Contents

1. [Executive Summary & Architectural Diagnosis](#1-executive-summary--architectural-diagnosis)
2. [Architectural Decision Record (Accepted D1–D4 Baseline)](#2-architectural-decision-record-accepted-d1d4-baseline)
3. [Pillar 1 — Hand-Rolled Primitives & 3rd-Party Dependency Purge (`53 -> 15` Direct Deps)](#3-pillar-1--hand-rolled-primitives--3rd-party-dependency-purge-53---15-direct-deps)
4. [Pillar 2 — First-Principles Storage Architecture (`zenon-store`, `FlatOverlay`, `HotStateCache`, `BatchCommitter`)](#4-pillar-2--first-principles-storage-architecture-zenon-store-flatoverlay-hotstatecache-batchcommitter)
5. [Pillar 3 — Refined Acyclic Crate DAG (`L0`–`L9`), Type-Safe Errors & Zero-Alloc Core/VM](#5-pillar-3--refined-acyclic-crate-dag-l0l9-type-safe-errors--zero-alloc-corevm)
6. [Pillar 4 — 4-Stage Multi-Core Sync Pipeline, O(1) Materialized Indexes & Consensus Seams](#6-pillar-4--4-stage-multi-core-sync-pipeline-o1-materialized-indexes--consensus-seams)
7. [Pillar 5 — Concurrency Rank Collapse (`L0`–`L7`), P2P, Pillar, Hardened RPC & Deterministic `MockNode`](#7-pillar-5--concurrency-rank-collapse-l0l7-p2p-pillar-hardened-rpc--deterministic-mocknode)
8. [Non-Negotiable Consensus Parity Invariants & 11-Suite Formal Verification Upgrade](#8-non-negotiable-consensus-parity-invariants--11-suite-formal-verification-upgrade)
9. [Phased Implementation Roadmap (Phases 0–8)](#9-phased-implementation-roadmap-phases-08)

---

## 1. Executive Summary & Architectural Diagnosis

### 1.1 Live Alphanet Genesis-to-Tip Benchmark & Micro-Latency Baseline

`zenon-rs` v1 (`0ebd972`) successfully completed Phase 1 of the **Bun-in-Rust** methodology: a 1:1 behavioral port of all 56 Go packages in `go-zenon/dev` into 14 acyclic Rust crates with zero consensus divergences, validated against 13 golden-vector suites (`25,343` lines), 4 Bend 2.0.40 formal proof suites (`160` laws, `101` mutants, `21` fault hooks), and a 6-node mixed Go+Rust adversarial testnet fuzzer.

However, live Alphanet Genesis-to-Tip benchmarks (18-core Apple Silicon, identical peer set) demonstrate that **translating Go line-for-line into Rust only achieved a `1.56x–2.0x` speedup over legacy `go-zenon`**, whereas redesigning the execution, storage, caching, indexing, and sync architecture (`go-zenon-v1`) achieved a **`~4.5x` speedup over `zenon-rs` v1 (`~7x–10x` over `go-zenon`)** even in garbage-collected Go:

| Client Implementation | Language & Storage Engine | Height Reached (Same Window) | Sustained Sync Rate (Populated / Early Empty) | Effective Latency / Momentum | Full Alphanet Sync (`14.8M+`) | Consensus Diffs |
|---|---|---:|---|---:|---|---:|
| **`go-zenon`** (`dev` `175f305`) | Go 1.26 / `syndtr/goleveldb` | `2,096,937` | `~540–600 mom/s` (periodic L0 stalls) | `~1,760 µs` | `~7–9 hours` | `0` |
| **`zenon-rs` v1** (`64eb6a7` / `0ebd972`) | Rust 1.90 / 5x `fjall 3.1.13` | `3,276,636` | `~1,110–1,230 mom/s` | `~820 µs` | `~3.5–4 hours` | `0` |
| **`go-zenon-v1`** (reference redesign) | Go 1.26 / `cockroachdb/pebble/v2` | **`14,769,798` (live tip)** | `~5,800 mom/s` / `8,000–15,000+ mom/s` | **`~172 µs`** | **`< 30–45 min`** | `0` |
| **`zenon-rs` v2 (Target)** | Rust 1.90 / `zenon-store` (`HeightLog` + `redb 5.0` CoW B+Tree) | **Live Tip** | **`6,000–10,000+ mom/s`** / `15,000–25,000+ mom/s` | **`~100–150 µs`** | **`< 20–30 min`** | **`0`** |

#### Per-Momentum Micro-Latency Breakdown (10 User Blocks + 2 Contract Receives, ~180 KV Ops)

| Execution Stage | `go-zenon/dev` | `zenon-rs` v1 (`0ebd972`) | `go-zenon-v1` | `zenon-rs` v2 Target & Mechanism |
|---|---:|---:|---:|---|
| **1. RLP/Proto Decode + `ComputeHash` + PoW** | `180 µs` | `85 µs` | `22 µs` (Stage-2 pool) | **`12–16 µs` effective** (`std::thread` CPU pool, `[u8; 306]`/`[u8; 176]` stack hash, `u128` PoW) |
| **2. Signature Verification (11 Ed25519 sigs)** | `440 µs` | `290 µs` | `45 µs` (Stage-2 pool) | **`25–35 µs` effective** (Stage-2 parallel `ed25519-dalek` / SIMD verification + `PreverifiedFlags`) |
| **3. State Reads (`AccountStore`, `Mailbox`, `Spork`, `Cache`)** | `520 µs` | `140 µs` | `35 µs` | **`20–28 µs`** (Stage-3 8-thread MVCC prefetcher + 256-shard `HotStateCache` + O(1) `SporkIndex`) |
| **4. VM Execution + 256-bit Math + `ChangesHash`** | `210 µs` | `110 µs` (`BigInt`, `BTreeMap`) | `40 µs` | **`22–30 µs`** (Copy `[u64; 4]` `U256`/`I512`, lock-free `FlatOverlay` arena, `[u8; 128]` stack keys) |
| **5. `RollbackPatch` + Durable Commit (`nom`+`cache`+`consensus`)** | `410 µs` | `195 µs` (3 unfsynced `fjall` writes) | `30 µs` amortized | **`18–25 µs` amortized** (0-miss in-RAM `staged` inverse + 256-mom single-DB CoW `fdatasync` + `HeightLog`) |
| **Total Effective Latency / Momentum** | **`~1,760 µs`** | **`~820 µs`** | **`~172 µs`** | **`~97–134 µs` (`~7,400–10,300 mom/s`)** |

---

### 1.2 Why `zenon-rs` v1 Hit a Structural Ceiling

#### Quantitative Baseline of `zenon-rs` v1 (`0ebd972`)

| Workspace Metric | Current `zenon-rs` v1 Value | Root Architectural Issue |
|---|---:|---|
| **Total Rust LOC (`crates/**/*.rs`)** | `222,087` (`140,294` prod `src/` in 310 files; `74,647` test in 81 files; `7,146` examples in 6 files) | Bloated by Go-idiom shims: 7,135-LOC custom RPC/HTTP server over `axum`, 2,400-LOC Go flag/JSON emulators, duplicated `ProtoRw` |
| **Direct External `[workspace.dependencies]`** | **`53`** (`52` referenced; `4` 100% dead/unused) | Hybrid duplication: hand-rolled codecs, Argon2id, CLI flags, NAT, and log formatting *without* removing superseded crates |
| **Total Packages in `Cargo.lock`** | **`473`** (`14` workspace + **`459` external**, `33` duplicate versions up to 4x) | `libp2p` (`349` crates = 76%), `reqwest`/`axum`/`tokio-tungstenite`/`tower*`/`url` (`~185` crates), `fjall` (`66` crates) |
| **Concurrent LSM Engines per `znnd` Process** | **`5` separate `FjallDb` instances** | `nom`, `cache`, `consensus`, `nodeDB` (`<5 MiB`), `peerDB` (`<500 KiB`) — ~10 compaction threads, `448 MiB` fragmented caches |
| **Dynamic Trait-Object Dispatches (L0–L5 `src/` only)** | **`317` `Arc<dyn ...>` + `18` `Box<dyn ...>`** | 3-to-5-layer `EnableDeleteDb -> MergedDb -> SkipDeletedDb -> SubDb -> FjallRoRaw` decorator stacks per KV lookup |
| **Panic-as-Control-Flow Call Sites (L0–L5 `src/` only)** | **`268` `deal_with_err` + `12` `catch_unwind`** | Mechanical port of Go's `common.DealWithErr` + `Supervisor` `defer RecoverStack()` (`Backtrace::force_capture()` on unwind) |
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

All four strategic architectural boundaries (`D1`–`D4`) have been **explicitly accepted** and lock in the single dependency, storage, networking, cryptographic, and migration baseline for `zenon-rs` v2 (**`53 -> 15` direct workspace dependencies**, **`459 -> ~56` external crates in `Cargo.lock`**, **`0` duplicate crate versions**, and **100% wire, RPC, `ChangesHash`, and Bend formal parity**):

| ID | Decision Domain | Status & Accepted Baseline | Non-Selected / Contingency Alternatives | Locked Dependency Impact | Consensus / Wire Impact |
|---|---|---|---|---|---|
| **D1** | **Mutable State DB Engine** *(paired with hand-rolled `HeightLog` + `AtomicSnapFile`)* | **ACCEPTED — Option S-B:** `redb 5.0` pure-Rust CoW B+Tree (`1` external crate, `0` `unsafe` mmap, `0` compaction threads, `~220` LOC `RedbEngine` behind `StateBackend` in `crates/zenon-store`) for the unified 5-table `state.db` | *Option S-A (Contingency):* Hand-rolled 4 KiB `CowBTree` (`0` crates, `~1,450` LOC behind `StateBackend`).<br>*Option S-C (Rejected):* Tuned `fjall 3.1.13` (`66` crates, `10x–30x` write amp, `FjallIterator` re-seek) | `fjall` (`66` crates) -> **`1` crate (`redb = "5"`)** + `0`-crate `HeightLog` & `AtomicSnapFile` | **None (`0` diffs).** Physical DB layout is node-local (`< 30 min` fresh sync); `ChangesHash` is computed purely in RAM via `FlatOverlay`. |
| **D2** | **Post-`Libp2pSpork` P2P Transport** | **ACCEPTED — Option P2P-A:** Hand-rolled wire-exact libp2p-compatible stack (`TCP + /multistream/1.0.0 + Noise_XX_25519_ChaChaPoly_SHA256 [RFC 8439 ChaCha20-Poly1305] + /yamux/1.0.0 + /ipfs/ping/1.0.0 + /ipfs/id/1.0.0 + /znn/kad/1.0.0 + /znn/eth/1`, `~2,060` LOC, `0` extra crates) | *Option P2P-B (Contingency):* Trimmed `rust-libp2p` isolated behind `ModernBackend` in `zenon-p2p` (`~245` lockfile crates) | `libp2p` + `libp2p-stream` (`349` subtree / `251` exclusive crates) -> **`0` crates** (`Cargo.lock` drops **`459 -> ~56` external crates, `-88%`**) | **100% Wire-Identical** with `go-zenon` (`go-libp2p`) & `go-zenon-v1`; verified on Yamux `256 KiB` flow control, `go-libp2p-kad-dht` `FIND_NODE`, and 6-node `mixed-testnet-fuzzer`. |
| **D3** | **Cryptographic Primitives Boundary** | **ACCEPTED — Option C-A:** Retain the `11` constant-time / hardware-accelerated (`ARMv8 CE` / `SHA-NI` / `AES-NI`) RustCrypto + OS CSPRNG crates (`sha3`, `sha2`, `hmac`, `ed25519-dalek`, `curve25519-dalek`, `k256`, `aes-gcm`, `aes`, `ctr`, `zeroize`, `getrandom`) + hand-roll `ripemd160`, `blake2b`, `argon2id`, `bip39`, `bech32` | *Option C-B (Rejected):* Hand-rolling scalar `Keccak-f[1600]` (`-sha3`), `Edwards` PTLC decompress, `secp256k1` verify/recover, and `BIP-340` (`~1,085` LOC, forfeits `4x–8x` hardware SHA3 intrinsics) | Locks **`11` crypto/CSPRNG direct crates** (`+ serde`, `serde_json`, `tokio`, `redb` = **`15` total direct workspace deps**) | **100% Parity.** Wrapped behind consensus-pinned `zenon-common::crypto` adapters locked down by golden vectors + `arith_abi`/`bridge_swap` Bend laws. |
| **D4** | **Upgrade Execution Strategy** | **ACCEPTED — Option E-A (`spec/10` Bun Lesson #1):** Clean bottom-up topological migration (`Phases 0–8`, `L0 -> L9.5`) as sequential phase-gated PRs verifying migrated crate prefix `L0..Lk` + layer-local Bend suites | *Option E-B (Rejected):* Incremental in-place patching across legacy `Arc<dyn Db>` / `BigInt` traits (`~8,000+` LOC of throwaway conversion shims) | Deterministic single-trajectory eviction: **`53 -> 47 -> 48 -> 48 -> 47 -> 47 -> 45 -> 41 -> 15`** direct deps | Phases `0..6` gate `cargo check/clippy/test -p <L0..Lk>`, golden vectors, and layer-local Bend 2.0.40 `--verdict`; Phase 7 unlocks full `--workspace`. |

### Architectural Rationale & Historical Notes on Accepted Baseline (`D1`–`D4`)

1. **`D1 = S-B` (`redb 5.0` CoW B+Tree + `HeightLog` + `AtomicSnapFile`):**
   - **85%+ of on-disk bytes** (`0x66` forward patches, `0x77` rollback patches, `0x02` `MomentumProto` commits) move out of the B-tree into our ~350-LOC hand-rolled **`HeightLog`** (`1.0x` write amplification, zero compaction), and `nodeDB`/`peerDB` move into ~120-LOC **`AtomicSnapFile`**. Only the `~200–600 MiB` mutable KV state lives in the unified 5-table `state.db` CoW B+Tree.
   - `redb 5.0.1` brings **only 1 normal transitive dependency** (`libc` on Unix / `windows-sys` on Windows — already pulled by `std`/`tokio`), `0` proc-macros, `0` `unsafe` `mmap` hazards, `0` background compaction threads, native `DoubleEndedIterator`, and battle-tested dual-slot `fdatasync` crash safety — slashing storage crates from `66` (`fjall`) to `1` (`redb`). Because `RedbEngine` sits strictly behind `zenon_store::engine::StateBackend`, *Option S-A* (`CowBTree`, summarized in §4.3.3) remains a clean module-local zero-crate contingency if ever needed without branching workspace counts.
2. **`D2 = P2P-A` (Wire-Exact Hand-Rolled Stack & Rust L1 Industry Precedent):**
   - **Industry Precedent:** Modern production Rust L1 clients have systematically moved away from monolithic `rust-libp2p` for focused wire stacks — notably **Polkadot/Parity (`litep2p`)** replacing `rust-libp2p` in the Polkadot SDK, **Paradigm's Reth** owning its DevP2P/RLPx/discv4 stack directly, and **Commonware** building minimal zero-bloat P2P primitives.
   - **Why Zenon Fits Purpose-Built P2P:** `libp2p 0.54` + `libp2p-stream` accounts for **`349` of `459` external crates (`76.0%` of `Cargo.lock`)** and `4,158` LOC of `SwarmShared` adapter glue (`zenon-p2p/src/libp2p/server.rs`), yet Zenon uses **zero** Gossipsub, QUIC, Relay, AutoNAT, WebRTC, or Bitswap — only stream-oriented `/znn/eth/1` and `/znn/kad/1.0.0` (`FIND_NODE`) plus `/ipfs/id/1.0.0` and `/ipfs/ping/1.0.0` over `TCP + /multistream/1.0.0 + Noise_XX_25519_ChaChaPoly_SHA256 + /yamux/1.0.0`. Implementing those exact 6 wire protocols in `~2,060` LOC (reusing `curve25519-dalek` X25519 + `k256` + `sha2` + ~160-LOC RFC 8439 `ChaCha20-Poly1305`, `0` extra crates) collapses `Cargo.lock` to **`~56` external crates total**, paired with dedicated Phase 6 verification on **Yamux `256 KiB` window flow control** and **`go-libp2p-kad-dht` `FIND_NODE` interop**.
3. **`D3 = C-A` (Hardware-Accelerated Constant-Time RustCrypto Core):**
   - Unlike Go (`crypto/ed25519`, `crypto/sha256`, `crypto/aes` in stdlib), Rust's `std` ships zero cryptographic primitives. Retaining the `11` minimal RustCrypto + OS CSPRNG crates preserves constant-time secret-key execution (`Ed25519` Pillar signing, `secp256k1` RLPx/Noise identity, `AES-256-GCM` wallet encryption) and `4x–8x` `ARMv8 CE` / `SHA-NI` / `AES-NI` hardware intrinsics, while hand-rolling `ripemd160`, `blake2b`, `argon2id`, `bip39`, `bech32`, `U256`/`I512`, `protowire`, `RLP`, `hex`, and Go `base64` eliminates every consensus-quirk crate.
4. **`D4 = E-A` (Bottom-Up Topological Migration Without Adapter Shims):**
   - Upgrading strictly bottom-up (`L0 -> L9.5` across Phases `0–8`) avoids ~8,000+ LOC of throwaway `BigInt <-> U256` and `Arc<dyn Db> <-> FlatOverlay` shims, verifies each migrated prefix `L0..Lk` with golden vectors and layer-local Bend suites, and evicts each dependency in the exact phase its final consumer crate migrates.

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

Replacing heap-allocated `num_bigint::BigInt` (`Vec<u32>`), `SubDb` prefix `Vec<u8>` joins, `BTreeMap` overlays, and boxed futures/iterators with stack-value `[u64; 4]` `U256`, `[u8; 306]`/`[u8; 176]` hash buffers, `[u8; 128]` key buffers, and contiguous-arena `FlatOverlay` eliminates **tens of thousands of allocator calls per momentum** while collapsing `Cargo.lock` from **473 packages (`459` external, `33` duplicates)** to **`~71` total packages (`~56` external + `15` workspace, `0` duplicates, `-88%` external crates)** under the accepted `D1=S-B + D2=P2P-A + D3=C-A` baseline.

---

### 3.2 Complete 53-Crate Master Audit & Disposition Table

Every one of the **53 external entries** in `/Users/user/Github/zenon-rs/Cargo.toml` (`lines 44–100`) is accounted for below:

| # | Workspace Crate & Current Spec (`Cargo.toml`) | Lockfile Subtree / Excl | Current Usage in `zenon-rs` v1 | Disposition | Concrete v2 Replacement & Target Module (`LOC`) |
|---:|---|---:|---|---|---|
| 1 | `sha3 = "0.10"` | `40` / `~2` | `Sha3_256` (`0x06`) & `Keccak256` (`0x01`) across all hashing & RLPx MACs | **Retain (`D3=C-A`)** | Retain hardware-accelerated `sha3` (`ARMv8 SHA3` / assembly) behind `zenon_common::crypto` value-cloning MAC/hash wrappers |
| 2 | `sha2 = "0.10"` | `39` / `~2` | `Sha256` (HTLC, Swap, RLPx KDF, BIP-39) & `Sha512` (SLIP-0010, PBKDF2) | **Retain** | Retain hardware-accelerated `sha2` (SHA-NI / ARMv8 CE) in `zenon-common`, `zenon-wallet`, `zenon-p2p` |
| 3 | `hmac = "0.12"` | `38` / `1` | `Hmac<Sha256>` (RLPx ECIES) & `Hmac<Sha512>` (SLIP-0010, BIP-39 PBKDF2) | **Retain** | Retain `hmac` (shares `digest` core with `sha2`/`sha3`, `1` thin crate) |
| 4 | `ripemd = "0.1"` | `38` / `1` | `Swap` & `Pillar.RegisterLegacy` Bitcoin `Hash160(pk)` (`zenon-common/src/crypto.rs`) | **Hand-Roll** | Pure-Rust 80-round `ripemd160` in `crates/zenon-common/src/crypto/ripemd160.rs` (`~140` LOC) |
| 5 | `blake2 = "0.10"` | `38` / `1` | `blake2b_256`/`blake2b_512` for Argon2id `H'` (`zenon-common/src/crypto.rs`) | **Hand-Roll** | Pure-Rust RFC 7693 12-round `blake2b` in `crates/zenon-common/src/crypto/blake2b.rs` (`~100` LOC) |
| 6 | `ed25519-dalek = { version = "2", features = ["rand_core"] }` | `54` / `~6` | Block/Momentum signing & RFC 8032 cofactorless `verify`, PTLC witness | **Retain** *(drop `"rand_core"` feature)* | Construct `SigningKey::from_bytes(&seed)` via `getrandom`; keep constant-time signing & batch/parallel verify |
| 7 | `curve25519-dalek = "4"` | `43` / `0` | PTLC `CompressedEdwardsY::decompress()` + `mul_by_cofactor()` (+ P2P-A Noise X25519) | **Retain** | Shared `ed25519-dalek` base; also provides Montgomery X25519 ECDH for P2P-A Noise XX (`0` extra crates!) |
| 8 | `k256 = { version = "0.13", features = ["ecdsa", "schnorr", "ecdh", "arithmetic"] }` | `56` / `~14` | Bridge/Swap high-S ECDSA recover, BIP-340 `verify_raw`, PTLC scalar mult, RLPx/Noise secp256k1 | **Retain** | Constant-time pure-Rust `secp256k1` wrapped behind strict high-S / `verify_raw` adapters in `zenon_common::crypto` |
| 9 | `argon2 = "0.5"` | `42` / `4` | Duplicate KDF in `zenon-wallet/src/password.rs:45-57` (fails on `<8B` salts!) | **Eliminate (0 new LOC!)** | Delete crate; promote existing `derive_argon2id_rfc9106` (`password.rs:62-431`) to sole Argon2id implementation |
| 10 | `aes-gcm = "0.10"` | `45` / `~6` | Wallet `KeyFile` `aes-256-gcm` (`aad = b"zenon"`, 12B nonce) | **Retain** | Constant-time AES-NI / ARMv8 PMULL authenticated encryption for wallet keys |
| 11 | `aes = "0.8"` | `37` / `0` | RLPx `AES-128-CTR` / `AES-256-CTR` frame & ECIES cipher | **Retain** | Already transitive dependency of `aes-gcm` (`0` extra crates) |
| 12 | `ctr = "0.9"` | `36` / `1` | RLPx `Ctr128BE` stream cipher mode (`zenon-p2p/src/legacy/rlpx.rs`) | **Retain** | Thin generic CTR mode over `aes::cipher` (`1` tiny crate, `0` allocs) |
| 13 | `bip39 = { version = "2", features = ["zeroize"] }` | `16` / `4` | Mnemonic <-> entropy & seed in `zenon-wallet/src/keystore.rs` | **Hand-Roll** | Static `include_str!` 2048-word table + SHA-256 checksum + 25-LOC `PBKDF2-HMAC-SHA512` (`ZeroizeOnDrop`, `~115` LOC) |
| 14 | `bech32 = "0.11"` | `1` / `1` | Partial Bech32 polymod in `zenon-common/src/types/bech32_codec.rs` | **Hand-Roll** | Full BIP-173/350 polymod + `convert_bits(5,8,pad=true)` in `zenon-common/src/types/bech32.rs` (`~130` LOC) |
| 15 | `rand = "0.8"` | `32` / `~6` | Non-consensus jitter, IDs, key/nonce bytes (causes **3x duplicate** `rand`/`rand_core`/`getrandom`!) | **Replace w/ `getrandom`** | Add `getrandom = "0.3"` (`1` OS-syscall crate) for CSPRNG + 35-LOC stack `WyRand` for non-crypto shuffle/jitter |
| 16 | `zeroize = { version = "1", features = ["derive"] }` | `6` / `2` | Scrubbing `KeyStore` entropy/seed/mnemonic & Argon2id 64 MiB blocks on `Drop` | **Retain** | Mandatory compiler-barrier secret scrubbing resistant to LLVM dead-store elimination |
| 17 | `hex = "0.4"` | `1` / `1` | Hex encode/decode across `Hash`, RPC, CLI, tests | **Hand-Roll** | Const 256-byte LUT `encode_hex`/`decode_hex` into stack arrays or `String` (`zenon-common/src/encoding/hex.rs`, `~45` LOC) |
| 18 | `base64 = "0.22"` | `1` / `1` (x2 in lock!) | Bridge/Swap pubkeys & sigs, `AccountBlock.data`, RPC byte fields | **Hand-Roll** | Go `StdEncoding`-exact `\r\n`-stripping + permissive-trailing-bit codec (`zenon-common/src/encoding/base64.rs`, `~110` LOC) |
| 19 | `regex = "1"` | `5` / `5` | 7 trivial ASCII validation patterns across `abi`, `wallet`, `vm` (pillars, token, accelerator) | **Hand-Roll** | Pure-ASCII `const`/slice byte validators in `zenon-common/src/ascii.rs` & `zenon-abi` (`~90` LOC, `0` allocs) |
| 20 | `alloy-rlp = { version = "0.3", features = ["derive"] }` | `8` / `4` | Header helpers in `zenon-nom/src/rlp.rs` (already manual!) & `zenon-p2p` frames | **Hand-Roll** | Canonical RLP header/scalar/iterative codec in `zenon-abi/src/rlp.rs` (or `zenon-common::rlp`, `~180` LOC) |
| 21 | `num-bigint = { version = "0.4", features = ["serde"] }` | `11` / `~4` | Heap `BigInt` across 129 files (`Amount`, balances, weights, rewards, PoW, DP) | **Hand-Roll** | Stack `Copy` `U256([u64; 4])` + `U512([u64; 8])` + `I512` + `WireUint` (`zenon-common/src/math/uint256.rs`, `~450` LOC) |
| 22 | `num-traits = "0.2"` | `2` / `1` | `Zero`/`One`/`ToPrimitive` traits for `BigInt` | **Eliminate** | Inherent `const ZERO`, `const ONE`, `is_zero()`, `low_u64()` methods on `U256`/`U512`/`I512` (`0` LOC) |
| 23 | `num-integer = "0.1"` | `3` / `1` | `Integer::div_floor` for `dp::next_resource_price` | **Eliminate** | Explicit `I512::floor_div` (`Div` toward $-\infty$) vs `I512::trunc_div` (`Quo` toward `0`) (`0` extra LOC) |
| 24 | `prost = "0.13"` | `10` / `4` (x2 in lock!) | Wire varint/tag helpers (`zenon-nom/src/proto.rs` is already hand-rolled!) + 8 tiny structs | **Hand-Roll** | `protowire` LEB128 + wire-type `0`/`1`/`2`/`3`/`4`/`5` (`fixed32`) codec (`zenon-common/src/protowire.rs`, `~180` LOC) |
| 25 | `prost-build = "0.13"` | `0` (orphaned) | **0 crates reference `prost-build`!** | **Eliminate (0 LOC)** | Delete orphaned entry from root `Cargo.toml` immediately |
| 26 | `bytes = "1"` | `1` / `0` | Buffer views in `prost`/`axum`/`tokio` | **Eliminate Direct** | Use `&[u8]` / `Box<[u8]>` / `Arc<[u8]>` directly across workspace crates (`tokio` keeps internal dep if needed) |
| 27 | `serde = { version = "1", features = ["derive"] }` | `5` / `~3` | Typed JSON serialization across 78 RPC schemas, `config.json`, golden vector tests | **Retain** | Zero-cost static visitor codegen for 78 RPC DTOs and golden-vector test suites |
| 28 | `serde_json = "1"` | `6` / `~4` | JSON-RPC payloads, `KeyFile`, `genesis.json`, `testdata/vectors/*.json` | **Retain** | Fast battle-tested JSON serializer paired with our Go-exact iterative `nom` / `config` pre-validators |
| 29 | `fjall = "3"` | **`66` / `20+`** | 5 LSM instances (`nom`, `cache`, `consensus`, `nodeDB`, `peerDB`) | **Replace w/ `redb` (`D1=S-B`)** | Replace all 5 `FjallDb` instances with `crates/zenon-store`: `HeightLog` (`~350` LOC, `0` crates) + `AtomicSnapFile` (`~120` LOC, `0` crates) + `redb = "5"` (`1` crate) unified 5-table `state.db` |
| 30 | `tokio = { version = "1", features = ["full"] }` | `24` -> **`9`** | Async I/O in `p2p`, `protocol`, `pillar`, `node`, `app` | **Trim & Isolate** | Trim to `features = ["rt-multi-thread", "net", "time", "sync", "signal"]` (`9` crates total; drops `tokio-macros`, `parking_lot`, `fs`, `process`); evict from `L0`–`L6` |
| 31 | `tokio-util = { version = "0.7", features = ["rt", "codec"] }` | `34` / `~3` | Only `CancellationToken` (45 files) & `Framed` | **Hand-Roll** | `CancellationToken` over `Arc<(AtomicBool, tokio::sync::Notify)>` (`zenon-common/src/cancel.rs`, `~60` LOC) |
| 32 | `futures = "0.3"` | `16` / `~6` | `BoxFuture`, `futures::select!`, stream combinators | **Eliminate** | Native `tokio::select!`, RPITIT / concrete `TransportStream` enum, `std::future::Future` (`0` external crates) |
| 33 | `parking_lot = "0.12"` | `10` / `~6` | Sync `Mutex`/`RwLock`/`Condvar` across 93 files | **Hand-Roll Wrapper** | Poison-proof `std::sync::{Mutex, RwLock, Condvar}` newtypes (`zenon-common/src/sync.rs`, `~65` LOC; futex-backed in Rust 1.90!) |
| 34 | `arc-swap = "1"` | `2` / `2` | `SwitcherServer` active backend & `FrontierView` pointer | **Hand-Roll** | `AtomicView<T>` + 2-phase QSBR deferred retirement (`zenon-common/src/atomic_view.rs`, `~90` LOC) |
| 35 | `lru = "0.12"` | `5` / `1` | Small bounded caches in `common`, `chain`, `consensus`, `protocol` | **Hand-Roll** | Contiguous slab-indexed `LruMap<K, V>` (`zenon-common/src/lru.rs`, `~100` LOC, `0` per-insert node allocs) |
| 36 | `libp2p = { version = "0.54", ... }` | **`349` / `251`** | Post-`Libp2pSpork` transport in `zenon-p2p/src/libp2p/` | **Eliminate via `P2P-A` (`D2`)** | Hand-roll wire-exact `Multistream 1.0 + Noise XX [RFC 8439 ChaCha20-Poly1305] + Yamux + Identify/Ping + /znn/kad/1.0.0 + /znn/eth/1` in `crates/zenon-p2p/src/modern/` (`~2,060` LOC, `-251` lockfile crates) |
| 37 | `libp2p-stream = "0.2.0-alpha"` | *(in #36)* | Raw `/znn/eth/1` stream opening on `libp2p` | **Eliminate via `P2P-A` (`D2`)** | Deleted under `D2 = P2P-A` — `/znn/eth/1` opens native Yamux streams directly (`0` adapter crates) |
| 38 | `socket2 = { version = "0.5", features = ["all"] }` | `12` / `1` (dup `0.5` vs `0.6`!) | UDP/TCP `SO_REUSEADDR` / buffer sizing in `zenon-p2p` | **Eliminate Direct** | `25`-LOC `libc::setsockopt` (`ws2_32` on Windows) helper in `zenon-p2p/src/net_opts.rs` (eliminates `socket2` 0.5/0.6 duplicate!) |
| 39 | `axum = { version = "0.8", features = ["ws"] }` | `108` / `~25` | HTTP `35997` & WS `35998` wrapper in `zenon-node/src/node/rpcstack.rs` | **Hand-Roll** | Minimal HTTP/1.1 + RFC 6455 WS server over `tokio::net::TcpListener` (`zenon-node/src/rpc/transport.rs`, `~650` LOC) |
| 40 | `tower = "0.5"` | `44` / `0` | **0 `.rs` imports anywhere in workspace!** | **Eliminate (0 LOC)** | Delete dead dependency from `Cargo.toml` immediately |
| 41 | `tower-http = { version = "0.6", features = ["cors", "trace"] }` | `79` / `~8` | **0 `.rs` imports anywhere in workspace!** (`CorsPolicy` was already hand-rolled!) | **Eliminate (0 LOC)** | Delete dead dependency from `Cargo.toml` immediately |
| 42 | `tokio-tungstenite = "0.26"` | `75` / `~12` (x2 in lock!) | Second redundant WS codec in `zenon-node/src/rpc/server/websocket.rs` | **Hand-Roll** | Unified into the ~650-LOC RFC 6455 WS codec (`<=15 MiB` frame, ~45-LOC SHA-1 `Sec-WebSocket-Accept`) |
| 43 | `reqwest = { version = "0.12", ... "rustls-tls" }` | **`146` / `~55`** | Localhost HTTP JSON-RPC test/fuzzer client (`znnd` makes **0** outbound HTTPS calls!) | **Hand-Roll** | ~80-LOC HTTP/1.1 POST JSON-RPC client over `tokio::net::TcpStream` (drops `rustls`, `ring` x2, `h2`, `hyper-util`!) |
| 44 | `clap = { version = "4", features = ["derive", "env"] }` | `21` / `14` | **100% dead code** in `zenon-app/src/action_{license,version}.rs` (`goflag.rs` parses CLI!) | **Eliminate (0 LOC)** | Delete 2 unused functions & remove `clap` from `Cargo.toml` |
| 45 | `thiserror = "2"` | `6` / `2` (x2 in lock!) | `#[derive(Error)]` in 22 files | **Hand-Roll Macro** | Declarative `define_error!` macro in `zenon-common/src/errors.rs` (`~40` LOC; `0` proc-macros, drops `thiserror-impl`/`syn`) |
| 46 | `anyhow = "1"` | `1` / `1` | Generic `Result` in 11 files in `zenon-app` | **Eliminate** | Typed `AppError` enum in `zenon-app` (`0` external crates) |
| 47 | `tracing = "0.1"` | `10` / `2` | Log macros (`logs.rs` already implements custom `log15` formatting!) | **Hand-Roll** | Lock-free `4,096`-slot `RingLogger` + `zinfo!`/`zwarn!`/`zerror!` macros (`zenon-common/src/logs.rs`, `~220` LOC) |
| 48 | `tracing-subscriber = { version = "0.3", ... }` | `26` / `6` | Global subscriber + brittle `MockTracingSubscriber` string-scraping in `MockZenon` | **Eliminate** | Replaced by `RingLogger` per-instance `LogSink` + typed `ExecutionReceipt` in `MockNode` |
| 49 | `fs2 = "0.4"` | `5` / `1` | DataDir `.lock` / `ZENON.LOCK` exclusive file locking (3 files) | **Eliminate (Stdlib!)** | Rust 1.90 stdlib `std::fs::File::try_lock()` (`zenon-common/src/fs_lock.rs`, `~15` LOC, `0` crates!) |
| 50 | `flate2 = "1"` | `7` / `3` | Optional HTTP `Accept-Encoding: gzip` on JSON-RPC responses (`rpcstack.rs`) | **Hand-Roll** | ~240-LOC RFC 1952 gzip + RFC 1951 fixed-Huffman LZ77 compressor in `zenon-node/src/rpc/gzip.rs` (`0` crates) |
| 51 | `sysinfo = "0.33"` | `32` / `10` | Single RPC endpoint `stats.osInfo` (`rpc/api/stats.rs`) | **Hand-Roll** | ~120-LOC `uname`/`sysctl` (macOS), `/proc/meminfo` (Linux), `GlobalMemoryStatusEx` (Windows) in `zenon-node/src/os_info.rs` |
| 52 | `url = "2"` | `36` / `~14` | Only **3 `Url::parse` calls** in `rpc/server/{client,http,websocket}.rs` | **Hand-Roll** | ~50-LOC `http://` & `ws://` host/port/path parser (eliminates `idna` + ICU Unicode tables!) |
| 53 | `tempfile = "3"` | `35` / `~5` | Leaked into prod `[dependencies]` of `zenon-wallet` (`keyfile.rs`) & `fjall` | **Evict from Prod** | `KeyFile` already writes `.keyfile-<rand>.tmp` in `wallet_dir`; replace test tempdir with 40-LOC RAII `ScratchDir` (`0` crates) |

#### Locked Target `[workspace.dependencies]` Manifest (`15` Direct Crates)

```toml
# Locked zenon-rs v2 [workspace.dependencies] manifest (Accepted D1=S-B + D2=P2P-A + D3=C-A):
# 15 direct external crates -> ~56 external crates in Cargo.lock (0 duplicate versions, -88% vs v1's 459!)
sha3 = "0.10"
sha2 = "0.10"
hmac = "0.12"
ed25519-dalek = "2" # Defaults to ["fast", "std", "zeroize"] without "rand_core"
curve25519-dalek = { version = "4", default-features = false, features = ["alloc", "precomputed-tables", "zeroize"] }
k256 = { version = "0.13", default-features = false, features = ["std", "precomputed-tables", "ecdsa", "schnorr", "ecdh", "arithmetic"] }
aes-gcm = "0.10"
aes = "0.8"
ctr = "0.9"
zeroize = { version = "1", features = ["derive"] }
getrandom = "0.3"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", default-features = false, features = ["rt-multi-thread", "net", "time", "sync", "signal"] }
redb = "5"
```

---

### 3.3 Exact Engineering Specifications for Every Hand-Rolled Primitive

#### 3.3.1 Fixed-Width Stack Consensus Arithmetic: `U256`, `U512`, `I512` & `WireUint` (`crates/zenon-common/src/math/uint256.rs`, `~450` LOC)

Replaces `num-bigint`, `num-integer`, and `num-traits` across all 129 files with **zero heap allocations (`Copy`, stack-resident)**:

```rust
/// Unsigned 256-bit integer in little-endian u64 limbs: value = sum(limbs[i] * 2^(64*i)).
#[repr(C)]
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash)]
pub struct U256(pub [u64; 4]);

/// Unsigned 512-bit intermediate for reward settlement (amount * duration * budget) and DP math.
#[repr(C)]
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash)]
pub struct U512(pub [u64; 8]);

/// Signed 512-bit intermediate for Dynamic Plasma signed deltas and ABI two's-complement math.
#[derive(Copy, Clone, Default, Eq, PartialEq)]
pub struct I512 {
    pub neg: bool, // Invariant: false when mag == U512::ZERO
    pub mag: U512,
}

/// Wire-exact unsigned integer for AccountBlock.amount:
/// inline stack U256 for 99.9999% of values (< 2^256), rare Box<[u8]> fallback ONLY for >= 2^256
/// untrusted wire inputs so BigIntToBytes never truncates >= 2^256 (PORTING.md §2.1 & §4).
#[derive(Clone, Eq, PartialEq)]
pub enum WireUint {
    Inline(U256),
    OversizedBe(Box<[u8]>), // Canonical minimal big-endian, len > 32, leading byte != 0
}
```

**Mandatory Behavioral Contracts (`Bend arith_abi` Verified):**
1. **Comparison (`Ord`):** Lexicographic from most-significant limb `limbs[3]` down to `limbs[0]`.
2. **Checked & Widening Arithmetic:**
   - `U256::checked_add`, `checked_sub`, `saturating_sub`, `widening_mul(self, rhs: U256) -> U512` (schoolbook 4x4 `u128` MAC, `0` branches).
   - `U512::div_rem(self, divisor: U512) -> (U512, U512)`: Knuth Algorithm D over `u64` limbs using `u128` trial quotients; panics only on `divisor == 0` (callers guard `0` explicitly).
3. **`trunc_div` (`Quo`) vs. `floor_div` (`Div`) — Explicit Named Methods (`NO` ambiguous `std::ops::Div` on `I512`!):**
   - `I512::trunc_div(self, rhs: I512) -> I512` (**Go `big.Int.Quo`**, truncates toward `0`): `q_mag = self.mag / rhs.mag`, `neg = (self.neg ^ rhs.neg) && !q_mag.is_zero()`. Used in `zenon-pow`.
   - `I512::floor_div(self, rhs: I512) -> I512` (**Go `big.Int.Div` when `rhs > 0`**, Euclidean division $0 \le r < |b|$): compute `(q, r) = self.mag.div_rem(rhs.mag)`. When `self.neg && !rhs.neg && !r.is_zero()`, return `-(q + 1)`! Mandatory in `dp::next_resource_price` (`used_plasma < target_plasma`).
4. **Byte & Limb Conversions:**
   - `U256::to_bytes32(self) -> [u8; 32]`: Big-endian 32-byte left-padded (`0 -> [0u8; 32]`), matching `common.BigIntToBytes` for all canonical state balances (`[0x08]`, `[0x03]||zts`, `[0x05]` plasma) and `AccountBlockProto.amount`.
   - `U256::to_minimal_be<'a>(&self, scratch: &'a mut [u8; 32]) -> &'a [u8]`: Writes big-endian bytes and strips leading `0x00`s (`0 -> &[]`), matching `big.Int.Bytes()` for `ConsensusPointProto.weight`/`totalWeight`, `PillarDelegationProto.weight`, RLP `Amount`, and pre-`DynamicPlasmaSpork` ECDSA coordinates (PR #347).
   - `U256::low_u64(self) -> u64`: Returns `self.0[0]` (`x mod 2^64`), matching Go `big.Int.Uint64()` without failing above `u64::MAX`.
   - **PR #346 PoW Target Math (`zenon-pow/src/pow.rs`):**
     - `difficulty == 0 -> [0u8; 8]`.
     - Unsigned (`check_pow_nonce`): `const TWO_64: u128 = 1u128 << 64; let q = TWO_64 / (difficulty as u128); let target = TWO_64.wrapping_sub(q) as u64;` (`to_le_bytes()`).
     - Legacy (`check_pow_nonce_legacy` for historical pre-DP replay when `difficulty >= 1 << 63`): `let d_signed = (difficulty as i64) as i128; let q: i128 = (1i128 << 64) / d_signed;` (Rust `/` truncates toward `0`, matching `Quo`!); `let x: u128 = ((1i128 << 64) - q) as u128; let target = x as u64;` (`2^63 -> 2`, `2^64 - 2 -> 2^63`, `2^64 - 1 -> 0`).

#### 3.3.2 `protowire` Iterative Protobuf v3 Wire Codec (`crates/zenon-common/src/protowire.rs`, `~180` LOC)

Replaces `prost` and `prost-build`:
- **Primitives:** `encode_varint(v: u64, buf: &mut Vec<u8>)`, `decode_varint(src: &mut &[u8]) -> Result<u64, ProtoError>` (max 10 bytes; 10th byte `> 0x01` rejected as `VarintOverflow`), `decode_tag(src) -> Result<(u32, WireType), ProtoError>` (`field_number == 0` rejected).
- **Supported Wire Types:** `0` (`Varint`), `1` (`Fixed64`), `2` (`Bytes`), `3`/`4` (`StartGroup`/`EndGroup` — skipped iteratively with an independent `MAX_GROUP_DEPTH = 10_000` counter), `5` (`Fixed32` — 4-byte little-endian `u32`, required for `ProducerDetailProto.{factual_num, expected_num}`).
- **Proto3 & `go-zenon` Parity Rules:** Omit default scalars (`0`, `""`, `&[]`); unknown field tags and mismatched wire types skip cleanly via `skip_field_iterative`; `AccountBlockProto` skips tag `16` (`15 = fused_plasma`, `17 = difficulty`); `AccountBlockProto::decode` uses an explicit heap `Vec<DecodeFrame>` work-stack capped at `MAX_DESCENDANT_DEPTH = 10_000` (`0` recursion on thread stack).

#### 3.3.3 Canonical Iterative RLP Codec (`crates/zenon-abi/src/rlp.rs`, `~180` LOC)

Replaces `alloy-rlp` (`0.3` + `alloy-rlp-derive`):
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

#### 3.3.8 Stdlib Concurrency, `AtomicView` (QSBR), `LruMap`, `RingLogger`, `DirLock` & `define_error!` (`crates/zenon-common/src/`, `~590` LOC Total)

- **`sync.rs` (`~65` LOC):** `pub struct Mutex<T>(std::sync::Mutex<T>);` and `pub struct RwLock<T>(std::sync::RwLock<T>);` recovering poison via `.unwrap_or_else(PoisonError::into_inner)` + optional debug-build `LockRank` tracking (§7.1).
- **`cancel.rs` & `task.rs` (`~140` LOC):** `CancellationToken` (`AtomicBool` + `tokio::sync::Notify` + child propagation) and `TaskGroup` (explicit `spawn_async` / `spawn_os_thread` with deterministic `cancel_and_join_all()`).
- **`atomic_view.rs` (`~90` LOC):** Lock-free reader load (`AtomicPtr` / epoch-counted `Arc<T>`) + 2-phase QSBR deferred retirement queue (`100ms` idle debounce, `256` soft / `512` hard pending snapshot threshold) so readers never block writers and writers never close an active snapshot.
- **`lru.rs` (`~100` LOC):** Contiguous `Vec<LruNode<K, V>>` doubly-linked via `u32` indices + `HashMap<K, u32>`, `0` heap allocations after warm-up.
- **`logs.rs` (`~220` LOC):** `RingLogger` with a `4,096`-slot lock-free MPSC ring buffer drained by one background OS thread holding a `64 KiB` write buffer (`250ms` periodic flush; immediate synchronous flush on `WARN`/`ERROR`/`CRIT`), plus an optional per-node `Arc<dyn LogSink>` for tests.
- **`fs_lock.rs` (`~15` LOC):** Exclusive non-blocking file lock via Rust 1.90 `std::fs::File::try_lock()` (`FileLockError::Contended`).
- **`errors.rs` (`~40` LOC):** Declarative `define_error!` macro implementing `Display`, `Error`, `From`, and `CodedError { fn error_code(&self) -> i32 }`.

#### 3.3.9 `GoRandV1` Deterministic Consensus PRNG (`crates/zenon-consensus/src/go_rand.rs`, `360` LOC) & Non-Crypto `WyRand` (`~35` LOC)

- **`GoRandV1` (Already hand-rolled & retained 1:1 for Pillar Elections):** Exact port of Go `math/rand` v1 Mitchell–Reeds additive lagged Fibonacci generator (`LEN = 607`, `TAP = 273`, `MASK = (1i64 << 63) - 1`, `A = 48271`, `Q = 44488`, `R = 3399`, `RNG_COOKED: [i64; 607]`):
  - `seed(proof_height as i64)`: normalizes `s = seed % 2_147_483_647; if s < 0 { s += 2_147_483_647; } if s == 0 { s = 89_482_311; }`, runs Park–Miller Lehmer warm-up XOR-multiplying against `RNG_COOKED`, and initializes `tap = 0`, `feed = LEN - TAP` (`334`).
  - `int63()` advances `tap`/`feed` modulo `607` (`vec[feed] = vec[feed].wrapping_add(vec[tap])`).
  - `int31n(n: i32) -> i32`: power-of-two fast path `if n & (n - 1) == 0 { return self.int31() & (n - 1); }`, else rejection-samples `v = self.int31()` against `max = i32::MAX - (1u32 << 31).wrapping_rem(n as u32) as i32`.
  - **CRITICAL `perm(n)` Tap Law:** Loops `for i in 0..n { let j = self.int31n((i + 1) as i32) as usize; m[i] = m[j]; m[j] = i; }` — **at `i = 0`, `int31n(1)` MUST execute to consume 1 PRNG tap** before `i = 1`!
- **`WyRand` (`zenon-common/src/rand.rs`, `~35` LOC):** Seeded from `getrandom::fill`, provides `u64` non-cryptographic jitter/shuffling in P2P/RPC (`0` `rand` crates).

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
- **Platform `osInfo` (`zenon-node/src/os_info.rs`, `~120` LOC, replacing `sysinfo` #51 for `stats.osInfo`):** Populates `os`, `platform`, `platformVersion`, `kernelVersion`, `memoryTotal`, `memoryFree`, `numCPU`, and `numGoroutine` via `libc::uname` + `sysctlbyname` (`hw.memsize`, `kern.osproductversion`, `vm_statistics64`) on macOS, `/proc/meminfo` + `/etc/os-release` + `/proc/version` on Linux, and `GlobalMemoryStatusEx` + `RtlGetVersion` on Windows (`numGoroutine` reports `Node`'s active `TaskGroup` counter).
- **RFC 8439 `ChaCha20-Poly1305` AEAD (`zenon-p2p/src/modern/chacha20poly1305.rs`, `~160` LOC for P2P-A `/noise`):** 20-round `[u32; 16]` ChaCha20 block function (`counter = 0` derives one-time Poly1305 `(r, s)` key with `r &= 0x0ffffffc0ffffffc0ffffffc0fffffff`; `counter >= 1` XOR-streams payload), 5x26-bit limb `GF(2^130 - 5)` Poly1305 MAC over `pad16(aad) || pad16(ciphertext) || le_u64(aad.len()) || le_u64(ct.len())`, constant-time 16-byte tag verification (`0` secret-dependent branches), and `Zeroize` on key schedules (`0` extra crates).

---

## 4. Pillar 2 — First-Principles Storage Architecture (`zenon-store`, `FlatOverlay`, `HotStateCache`, `BatchCommitter`)

### 4.1 Ground-Truth Workload Analysis Across All Five Stores

Inspecting `crates/zenon-common/src/db/{leveldb,versioned_db,patch,enable_delete,merged}.rs`, `crates/zenon-chain/src/cache/{store,extractor,storage/db}.rs`, `crates/zenon-consensus/src/storage/db.rs`, and `crates/zenon-p2p/src/{discover/database,libp2p/peerdb}.rs` exposes a fundamental architectural mismatch: `zenon-rs` v1 runs **five general-purpose LSM-trees** for workloads that are overwhelmingly **append-only sequential height logs**, **small bounded in-RAM mutable state**, or **tiny peer tables**:

| # | v1 DB Instance | Physical Key Layout | Actual Write Pattern | Actual Read / Iteration / Rollback Pattern | 15M-Momentum Size |
|---:|---|---|---|---|---|
| **1** | **`nom`** (`LdbManager`) | `0x55 \|\| logical_key` (frontier)<br>`0x66 \|\| be_u64(h)` (`Patch.Dump()`)<br>`0x77 \|\| be_u64(h)` (`RollbackPatch.Dump()`)<br>`0x6d \|\| meta_key` (`genesis-spork-address`) | Single writer (`InsertGuard`).<br>**85%+ of bytes** (`0x66`, `0x77`, `0x55\|\|0x02\|\|be_u64(h)` `MomentumProto`, hash indexes `0x01`/`0x05`/`0x09`, account blocks) are **monotonically append-only** (truncated only at tail on `<=30`-block reorg `pop()`).<br>Only balances (`0x08`, `0x03\|\|zts`), frontiers (`0x00`), mailbox pending (`0x05`), `chainPlasma`, and contract rows (`0x04`) mutate in place. | Hot point `get`s on mutable account/contract state; forward prefix scans (`new_iterator`) on contract tables; `0x77` read only on `pop()` or historical `MA` (`<=360` heights, cached in L1/L2). | **Mutable state:** `~150–400 MiB` (fits in RAM!)<br>**Immutable history:** `~15–35 GiB` |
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
        HSC["HotStateCache (256 Shards, 128 MiB, Pos/Neg Hits)"]
        BC["BatchCommitter (Up to 256 Heights Coalesced in RAM)"]
        AV["AtomicView of FrontierView (Lock-Free MVCC + 2-Phase QSBR)"]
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
- **`O(1)` Reorg Truncation & Crash Reconciliation:**
  - `pop_above(target_height: u64)` truncates `heights.idx` to `target_height * 16` via `File::set_len`, truncates the active `seg_<N>.dat` to the end of `target_height`'s record, unlinks any empty trailing segment files, and calls `fdatasync`.
  - On startup, **the CoW B+Tree's committed `frontier.height` is the single source of truth**: `HeightLog::reconcile_to(btree_frontier_height)` automatically truncates any uncommitted tail bytes left in `seg_*.dat` or `heights.idx` by an interrupted batch before the B+Tree root superblock committed.

#### 4.3.2 Component 2: `AtomicSnapFile` (`crates/zenon-store/src/snap_file.rs`, `~120` LOC, `0` Crates)

Replaces the `nodeDB` and `peerDB` `FjallDb` instances in `zenon-p2p`:
- Binary envelope: `[b"ZSNP" (4B) || version: u32_le || payload_len: u32_le || sha3_256: [u8; 32] || payload]`.
- `PeerDb` (`<= 2,000` records, protecting `>= 24h` tenured peers) and `NodeDb` keep all records in an in-RAM `HashMap` (microsecond reads, zero blocking disk I/O on Tokio tasks!) and flush dirty snapshots via `write(".tmp", 0600) -> sync_all() -> rename() -> dir.sync_all()` every `30s` (if dirty) and unconditionally on `stop()`.

#### 4.3.3 Component 3: Unified 5-Table CoW B+Tree State Engine (`StateBackend` — Accepted `D1 = S-B`: `RedbEngine`)

Consolidating `nom_state`, `nom_meta` (`0x6d` `genesis-spork-address`), `chain_cache` (live `0x03`/`0x04` height-keyed entries + 100-height `cache_rb` ring), and `consensus_store` (`0x00`, `0x01`, `0x0a`) into **five isolated tables inside ONE `redb 5.0` CoW B+Tree database** (`<DataDir>/state.db`) eliminates multi-DB non-atomic commits: a 256-momentum commit updates `nom_state`, `chain_cache`, `chain_cache_rb`, and `consensus_store` in **one atomic dual-superblock transaction** (`0` cross-DB frontier skew on `SIGKILL`!).

```rust
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TableId {
    NomState = 0,       // Logical nom frontier keys (native delete, no 0x55 or [0x00] prefix!)
    NomMeta = 1,        // Node-local metadata (e.g. b"genesis-spork-address")
    ChainCache = 2,     // Derived fused/plasma/spork cache (1-byte PreserveEmptyValues tag!)
    ChainCacheRb = 3,   // Last 100 height rollback dumps for ChainCache
    Consensus = 4,      // 0x00||be_u64(period), 0x01||be_u64(epoch), 0x0a||hash[32]
}

pub trait StateSnapshot: Send + Sync + 'static {
    fn tx_id(&self) -> u64;
    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<SmallBytes>, StoreError>;
    fn range<'a>(&'a self, table: TableId, start: &[u8], end: &[u8]) -> Result<BTreeCursor<'a>, StoreError>;
}
```

- **Primary Implementation — `RedbEngine` (`crates/zenon-store/src/engine/redb_engine.rs`, `~220` LOC, `1` External Crate `redb = "5"`, Accepted `D1 = S-B`):**
  - Opens `redb::Builder::new().set_cache_size(256 * 1024 * 1024).create(path)` (`0` `unsafe` `mmap`, `0` background compaction threads) with 5 `TableDefinition<&[u8], &[u8]>` matching `TableId`.
  - `StateSnapshot` wraps `redb::ReadTransaction` (`Send + Sync`, zero reader mutexes). `BTreeCursor<'a>` wraps `redb::Range<'a, &[u8], &[u8]>` implementing native `DoubleEndedIterator` (`next()` and `next_back()`) with **zero chunked re-seeks** and arbitrary `u32` key sizes (eliminating `fjall`'s `u16` key panic and 275-LOC `FjallIterator` workaround).
  - `commit_batch` opens one `WriteTransaction`, sets `Durability::Immediate` (`fdatasync` dual-slot CoW commit), applies sorted table mutations across all 5 tables, and commits atomically.
- *Contingency Reference — Non-Selected Option S-A (`CowBTree`, `0` External Crates):* Because `RedbEngine` is encapsulated strictly behind `zenon_store::engine::StateBackend`, a hand-rolled 4 KiB page-slotted CoW B+Tree (`meta_a`/`meta_b` alternating superblocks with `SHA3-256` checksums, chained overflow pages `> 1,024B`, 2-`fdatasync` page-then-root commit, and `[PageFrame; 8]` bidirectional cursor, `~1,450` LOC) remains a drop-in module-local contingency if upstream `redb` ever diverges from project requirements, with zero impact on callers outside `crates/zenon-store/src/engine/`.

#### 4.3.4 Physical Delete Rules: Native `NomState` Deletes vs. `ChainCache` 1-Byte Empty-Value Tag

| Table | `Patch::Put(k, v)` Physical Action | `Patch::Delete(k)` / `Pop` Physical Action | Why Consensus Parity Is 100% Preserved |
|---|---|---|---|
| **`NomState`** | `btree.insert(k, v)` *(raw `v` without `[0x00]` prefix!)* | **`btree.remove(k)` (Native physical delete!)** | Expired HTLCs/PTLCs, cancelled fusions, claimed rewards, and popped `[0x05]` mailbox sends physically vanish from B+Tree leaves instead of leaking `[]` tombstones forever. `ChangesHash` is computed from `FlatOverlay` in RAM before physical commit, and `HeightLog` stores exact `rb_patch` for rollbacks. |
| **`ChainCache`** (`0x03`/`0x04`) | `btree.insert(k, [0x01] \|\| v)` *(note: when `CacheExtractor::delete` writes `v = &[]` at height `h`, stores **1-byte `[0x01]`**!)* | **`btree.remove(k)`** *(used by `pop()` rollback & `prune_account_cache`)* | Distinguishes **`Ok(Some(&[]))`** (a 1-byte `[0x01]` record meaning fused QSR / `chainPlasma` dropped to `0` at height `h`, shadowing heights `< h` in `find_value`) from **`Ok(None)`** (`NotFound`, key physically absent/pruned)! |

---

### 4.4 In-Memory Execution & Commit Pipeline (`FlatOverlay`, `HotStateCache`, `BatchCommitter`)

#### 4.4.1 Lock-Free Single-Owner `FlatOverlay` (`crates/zenon-store/src/overlay.rs`, `~380` LOC)

Replaces `MemDb(RwLock<BTreeMap>)`, `MergedDb`, `EnableDeleteDb`, `SkipDeletedDb`, `SubDb`, and `DisableNotFoundDb`:

```rust
pub enum StateView<'base> {
    Frontier(&'base FrontierView),           // Live committed tip (HotStateCache -> StateSnapshot + HeightLog)
    Staged(&'base StagedBatchView<'base>),   // Intra-batch view over h_0..h_{i-1} uncommitted BatchCommitter state!
    Historical(&'base HistoricalView),       // Lock-free reconstructed ancestor view (MA / historical RPC)
}

pub enum ValueSpan {
    Live { off: u32, len: u32 },             // Present payload in arena[off..off+len] (len == 0 is live empty!)
    Deleted,                                 // Explicit overlay.delete(k) tombstone (emits 0x00 in Patch::dump!)
}

pub struct FlatOverlay<'base> {
    base: StateView<'base>,
    arena: Vec<u8>,                          // Pooled contiguous key/value byte slab (reset with clear(), 0 reallocs)
    index: OpenIndex,                        // Open-addressed hash table mapping key hash -> u32 slot in entries
    entries: Vec<OverlayEntry>,              // { key_off: u32, key_len: u32, val: Option<ValueSpan> /* None = untouched! */ }
    undo_log: Vec<UndoEntry>,                // { entry_idx: u32, prev_val: Option<ValueSpan> }
    saved_cp: Option<usize>,                 // Cleared to None by BOTH reset() and done()!
    sorted_dirty: bool,                      // Invalidated on put/delete; lazily sorted ONLY if prefix_iter() is called
    sorted_indices: Vec<u32>,
}
```

- **Zero-Alloc `[u8; 128]` Stack Key Assembly (`AccountKeyBuf`):** All `AccountStore` (`[0x03] || addr[20] || sub`), `Mailbox` (`[0x04] || addr[20] || sub`), and embedded contract keys (`<= 96` bytes for 99.99% of keys; `SmallVec` fallback if `> 128` bytes) format directly into a stack `[u8; 128]` buffer, eliminating all `SubDb::join_bytes` heap allocations.
- **`O(1)` `save()` / `O(Δ)` `reset()` / `done()` & Untouched-vs-Tombstone Exactness:**
  - `save()` records `self.saved_cp = Some(self.undo_log.len())`.
  - **Both `reset()` AND `done()` clear `self.saved_cp = None`** (`if saved_cp.is_none()`, `reset()` is a strict no-op, preserving `vm/vm.go:459-461,487` and `TestReset_TwiceKeepsTheRestoredStore`).
  - **CRITICAL `ChangesHash` Rollback Rule:** `OverlayEntry.val` is `Option<ValueSpan>` where `None` means *untouched in this overlay*. If key `k` was `None` before `save()`, mutated after `save()`, and rolled back via `reset()`, `entries[entry_idx].val` reverts to **`None` (completely omitted from `into_sorted_patch` and `prefix_iter`)** — NEVER `Some(ValueSpan::Deleted)`! Conversely, an explicit `overlay.delete(k)` outside a rolled-back checkpoint sets `Some(ValueSpan::Deleted)` and **unconditionally emits `0x00 || uvarint(|k|) || k` in `into_sorted_patch()` even when `k` was absent in `base`**, preserving 100% parity with `EnableDeleteDb(full_delete=false)` + `MemDb::changes()`.
- **Exact `ChangesHash` Generation:** `into_sorted_patch(&mut self)` filters `entries` where `val.is_some()`, sorts them by `arena[key_off..key_off+key_len]` in ascending lexicographical byte order, and emits exact `goleveldb.Batch.Dump()` bytes (`0x01 || uvarint(|k|) || k || uvarint(|v|) || v` for `Some(Live)`, `0x00 || uvarint(|k|) || k` for `Some(Deleted)`).
- **Lazy Merged Prefix Iteration:** 99% of blocks perform only point `get`/`put`/`delete` and never sort `entries`. When a contract calls `prefix_iter(prefix)`, `FlatOverlay` sorts `sorted_indices` (entries with `val.is_some()`) once if `sorted_dirty` and runs a 2-way merge iterator between `sorted_indices` and `base.range(prefix_start, prefix_end)` (suppressing `Some(ValueSpan::Deleted)` keys while passing `None` untouched keys transparently from `base`).
- **Lock-Free `HistoricalView` (`crates/zenon-store/src/historical.rs`, `~190` LOC):** Reconstructs any ancestor state `h_target <= frontier_height` **without holding any global store lock across disk I/O**:
  - If `h_target` lies inside an active 256-momentum batch `h_0..h_{i-1}`, folds `BatchCommitter`'s in-RAM `rb_patch`es `(i - 1) down to target` over `StagedBatchView`.
  - For committed heights, probes a sharded lock-free rollback cache (`L1 = 400` recent height delta maps covering the full `360`-momentum `AcknowledgementRequirement` window + `L2 = 16` folded overlays capped at `32 MiB`, purged on `pop()` before `FrontierView` publish), or reads `rb_dump` slices from `HeightLog` via lock-free `pread` and folds them over the pinned `FrontierView` `StateSnapshot`.

#### 4.4.2 256-Shard `128 MiB` `HotStateCache` (`crates/zenon-store/src/hot_cache.rs`, `~260` LOC)

- **Structure:** `[CacheLinePadded<Mutex<LruShard>>; 256]` (`512 KiB` byte budget per shard = `128 MiB` total), keyed by `WyHash64(logical_key)`.
- **Positive & Negative Caching:** Stores `CachedState::Present(InlineOrArcBytes)` **and** `CachedState::Absent`. Caching `Absent` turns guaranteed-miss probes on newly created block hashes (`0x01`, `0x05`, `0x09`), first-time sender/receiver mailboxes, and `rollback_patch` lookups into `~25 ns` L1 RAM hits instead of B-tree disk reads.
- **Deterministic Rewind Before `FrontierView` Publish:** Only the single writer (`InsertGuard`) mutates `HotStateCache` on commit or reorg. On `pop()`, `BatchCommitter` replays `rb_patch` directly into `HotStateCache` (`Put(k, v) -> Present(v)`, `Delete(k) -> Absent`) **before** publishing the rewound `FrontierView` via `AtomicView` — guaranteeing concurrent readers never observe stale post-reorg cache entries.

#### 4.4.3 256-Momentum Coalesced `BatchCommitter` & `ChainCache::add_coalesced_batch` (`crates/zenon-store/src/batch_committer.rs`, `~420` LOC)

Replaces the 768 unfsynced DB commits per 256 momentums with **one `HeightLog` `fdatasync` + one atomic CoW B+Tree `fdatasync`**:

1. **In-RAM Staging (`StagedBatchView`) & 0-Miss `rb_patch` Synthesis:**
   - Holds `base_snap: Arc<dyn StateSnapshot>`, `staged: HashMap<SmallBytes, ValueState>`, and `staged_momentums: Vec<(u64, SmallBytes, Patch)>` across up to `256` consecutive heights `h_0..h_k`.
   - Exposes **`StagedBatchView<'_>`** (`StateView::Staged`) to subsequent heights `h_i` (`i > 0`) inside the same batch: point `get(k)` checks `staged` first (`Live(v) -> Ok(Some(v))`, `Deleted -> Ok(None)`), then `HotStateCache`, then `base_snap`; `[0x02]||be_u64(h)` for `h in h_0..h_{i-1}` resolves directly from `staged_momentums`; `range(start, end)` lazily merges sorted `staged` entries in `[start, end)` with `base_snap.range(...)` so cross-momentum state reads inside a 256-block batch are 100% consistent before disk flush!
   - For each height `h`: appends `[0x00] -> HashHeightProto`, `[0x01]||hash -> be_u64(h)`, and `[0x02]||be_u64(h) -> mom_proto` directly to `patch` (zero `new_mem_db()`!).
   - Synthesizes `rb_patch` for height `h` by looking up every mutated key `k` in: (a) `staged` (`0` I/O if modified earlier in this 256-block batch!), else (b) `HotStateCache` (`0` I/O on cached `Present` or `Absent`!), else (c) `base_snap.get(NomState, k)`. Updates `staged[k]` with the new state.
2. **Per-Height Fail-Closed Spork Enforcement Guard:**
   - At **every individual height `h`** inside the batch, verifies `spork_index.all_enforced_implemented(h, &params.implemented_sporks)`. If height `h` reaches the enforcement height of an unimplemented spork, `BatchCommitter` immediately commits only the valid prefix `h_0..(h - 1)` (`enforcement_height - 1`), syncs to disk, and returns `ErrUnknownActiveSpork` (never committing across an unimplemented spork boundary!).
3. **`ChainCache::add_coalesced_batch`:**
   - Maintains a bounded `16,384`-entry `last_plasma: LruMap<Address, U256>` in RAM so `[0x05]` chain-plasma updates do not trigger reverse B+Tree iterator scans per block, coalesces height-keyed `0x03`/`0x04` writes and inline baseline-preserving account prunes (`retaining highest entry <= ack_height`), and updates the 100-height `ChainCacheRb` ring in the same CoW transaction.
4. **Two-Step Crash-Consistent Flush (`< 1%` Sync Overhead):**
   - Step A: Append all `N` height records to `HeightLog` and call `fdatasync` (`seg_*.dat` + `heights.idx`).
   - Step B: Apply deduplicated `staged` (`NomState`), `ChainCache`, `ChainCacheRb`, and `Consensus` mutations in **one CoW B+Tree write transaction** and `fdatasync` root superblock.
   - Step C: Apply `staged` into `HotStateCache` and atomically swap `AtomicView<FrontierView>` (scheduling old `FrontierView` for 2-phase QSBR idle-debounced retirement).

---

## 5. Pillar 3 — Refined Acyclic Crate DAG (`L0`–`L9`), Type-Safe Errors & Zero-Alloc Core/VM

### 5.1 Upgraded 10-Layer (`L0`–`L9`) Acyclic Workspace DAG (15 Crates)

`zenon-rs` v2 upgrades the workspace topology to match `go-zenon-v1`'s clean `L0`–`L9` domain separation by:
1. Extracting physical & overlay storage out of `zenon-common::db` into **`crates/zenon-store` (`L1`)**, leaving `zenon-common` (`L0`) 100% pure in-memory types, fixed-width math, crypto, error codes, sync primitives, and `ProtocolParams` (`0` disk or async network dependencies).
2. **Eliminating the `zenon-pow -> zenon-wallet` coupling wart:** Moving OS CSPRNG byte generation (`fill_random_bytes` via `getrandom`) into `zenon-common::crypto` removes `zenon-wallet` from `zenon-pow/Cargo.toml`.
3. **Eliminating the `zenon-vm -> zenon-wallet` & `zenon-genesis -> zenon-wallet` coupling warts:** Moving stateless Ed25519 signature verification (`verify_ed25519`) and public-key-to-address derivation into `zenon-common::crypto` restricts `zenon-wallet` (keystore/Argon2id/AES-GCM) strictly to `zenon-pillar`, `zenon-node`, and `zenon-app`!

```mermaid
flowchart TD
    L0["L0: zenon-common (types, U256/I512, crypto, protowire, errors, sync, RingLogger, ProtocolParams)"]
    L1A["L1: zenon-abi (ABI, RLP, constants, 12 embedded definitions)"]
    L1S["L1: zenon-store (HeightLog, redb 5.0 CoW B+Tree, AtomicSnapFile, FlatOverlay, HotStateCache, BatchCommitter)"]
    L2N["L2: zenon-nom (AccountBlock, Momentum, DetailedMomentum, iterative Proto/RLP/JSON)"]
    L2W["L2: zenon-wallet (BIP-39, SLIP-0010, Argon2id, AES-256-GCM KeyStore)"]
    L2P["L2: zenon-p2p (DevP2P RLPx/UDPv4, Modern /znn/eth/1 + Kad, SwitcherServer)"]
    L3["L3: zenon-pow (CheckPoWNonce, PR #346 Legacy PoW, DynamicPlasma)"]
    L4["L4: zenon-chain (Chain, Pools, ChainCache, SporkIndex, TimestampIndex, DelegationIndex)"]
    L5["L5: zenon-consensus (GoRandV1, Elections, Points, LegacyDposV1, ConsensusSwitcher)"]
    L6["L6: zenon-vm (Ordered Verifier, Typestate VmContext, Stateless Supervisor, 12 Contracts)"]
    L7G["L6.5: zenon-genesis (Alphanet Embedded Genesis & Mock Genesis)"]
    L7P["L7: zenon-protocol (eth/61 Handler, 4-Stage Sync Pipeline, 30-Block Reorg, Quarantine)"]
    L8["L8: zenon-pillar (PillarWorker, K-Way Max-Heap ContentSelector)"]
    L9N["L9: zenon-node (Node, Hardened HTTP/WS JSON-RPC 2.0, Subscribe, Deterministic MockNode)"]
    L9A["L9.5: zenon-app (znnd, libznn cdylib, devnet-keygen, genesishash)"]

    L1A --> L0
    L1S --> L0
    L2N --> L1A
    L2N --> L0
    L2W --> L0
    L2P --> L1A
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

*(Note: `L9N` [`zenon-node`] directly depends on all `L0`–`L8` crates in `Cargo.toml`; transitive arrows from `L9N` to `L0`–`L6` are elided above strictly for visual legibility. Assigning `zenon-genesis` rank `L6.5` and `zenon-app` rank `L9.5` ensures `zenon-protocol` `[dev-dependencies] -> zenon-genesis` and `zenon-app -> zenon-node` satisfy strict `rank(dep) < rank(crate)` with **zero** special-case exceptions!)*

**CI Acyclic Layer Gate (`scripts/check_dag.py` over `cargo metadata --no-deps`):** Enforces strict `rank(dep) < rank(crate)` across **both `[dependencies]` AND `[dev-dependencies]`** with zero exceptions. All cross-layer integration suites requiring `MockNode` or `rpc` remain strictly in `crates/zenon-node/tests/`.

---

### 5.2 Eliminating All 268 `deal_with_err` Panics, 12 `catch_unwind` Boundaries & `GoError` `&dyn Any` Reflection

In `zenon-rs` v1, 268 call sites (`58` in `zenon-abi/src/definition/*`, `13` in `zenon-chain`, `197` in `zenon-vm`) call `deal_with_err(...)` to panic on storage/decode errors, relying on 7 `std::panic::catch_unwind` wrappers in `Supervisor` (`supervisor.rs:246..476`) that call `Backtrace::force_capture()` and convert panics into `VmError::VmRunPanic`! Worse, `zenon-protocol/src/error.rs` (383 LOC) emulates Go's `errors.Is`/`errors.As` via pointer-identity `Sentinel`s and `&dyn Any` downcasting over `Arc<dyn GoError>`.

**`zenon-rs` v2 Type-Safe Error Separation Law:**
1. **Consensus Rejection vs. Fatal Storage I/O Split:**
   ```rust
   /// Distinguishes deterministic consensus contract rejections (which roll back FlatOverlay to
   /// saved_cp and emit a status-2 failed ContractReceive / refund!) from fatal local disk/corrupt
   /// errors (which MUST abort momentum execution immediately and NEVER commit a bogus status-2 block!).
   pub enum VmOutcomes<T> {
       Ok(T),
       ConsensusReject(VmError),   // All 148 deterministic verifier/VM/embedded error codes
       FatalStore(StoreError),     // Disk I/O, CRC32 mismatch, corrupt B+Tree page -> abort batch!
   }
   ```
   *(Note: Implemented cleanly as `Result<Result<T, VmError>, StoreError>` or `Result<T, ExecError>` where `ExecError::Revert(VmError)` rolls back the contract call while `ExecError::Store(StoreError)` propagates straight out of `Supervisor` via `?`!)*
2. **Fallible Storage & Context Signatures (Deleting `deal_with_err`):**
   - All `zenon-abi::definition::*` storage helpers (`get_*`, `save`, `delete`), `AccountStore` methods (`is_received`, `sequencer_pop_front`, `get_balance`, `set_balance`), `Mailbox` (`sequencer_push_back`), and `VmContext` methods (`add_balance`, `sub_balance`, `is_spork_enforced`) return `Result<_, StoreError>` / `Result<_, ExecError>`.
   - Delete `zenon_common::errors::deal_with_err` completely (`#Cargo clippy::disallowed_methods` bans `unwrap`, `expect`, and `catch_unwind` across `zenon-vm`, `zenon-chain`, `zenon-consensus`, and `zenon-protocol` `src/`).
3. **Typed `ProtocolError` Enum (Deleting `zenon-protocol/src/error.rs` `GoError`/`Sentinel`):**
   - Replace `Arc<dyn GoError>` + `Sentinel` pointer comparisons with a flat `#[derive(Debug, Clone, Eq, PartialEq)] pub enum ProtocolError` carrying structured variants (`Verifier(VerifierError)`, `Vm(VmError)`, `UncommittedBody { inner: Box<ProtocolError>, peer_id: PeerId }`, `SideChainRejected(SideChainReason)`, `UnknownActiveSpork(Hash)`, `ImportDeferred { until: Instant }`, `Store(StoreError)`), with deterministic `quarantine_disposition(&self)` and `poisons_candidate_hash(&self) -> bool` methods.

---

### 5.3 Zero-Allocation `ComputeHash`, Immutable `&AccountBlock` Verification & Typestate `VmContext`

#### 1. Fixed Stack-Buffer `ComputeHash` (`0` Heap Allocations)
- **`AccountBlock::compute_hash(&self) -> Hash` (`crates/zenon-nom/src/account_block.rs`):**
  - When `self.amount` is `WireUint::Inline(u256)` (100% of canonical blocks), assembles all 16 fields directly into a single **`let mut buf = [0u8; 306];`** stack array:
    `[0..8] version || [8..16] chain_id || [16..24] block_type || [24..56] prev_hash || [56..64] height || [64..104] MA(40B) || [104..124] addr(20B) || [124..144] to_addr(20B) || [144..176] amount.to_bytes32() || [176..186] zts(10B) || [186..218] from_hash || [218..250] desc_hash || [250..282] data_hash || [282..290] fused_plasma || [290..298] difficulty || [298..306] nonce(8B)` -> `sha3_256(&buf)`.
  - `descendant_blocks_hash()` streams `d.hash` (`[u8; 32]`) directly into a stack `Sha3_256` state (`0` `Vec` concat; `0` descendants -> `SHA3_256(b"")` const `EMPTY_SHA3`). `data_hash` uses `EMPTY_SHA3` when `data.is_empty()`.
- **`Momentum::compute_hash(&self) -> Hash` (`crates/zenon-nom/src/momentum.rs`):**
  - Assembles fields into **`let mut buf = [0u8; 176];`**: hashes `buf[..160]` when `self.version < 2`, or `buf[..176]` (appending `be_u64(next_fusion_price)` + `be_u64(next_work_price)`) when `self.version >= 2`.
  - `content.hash()` streams each 60-byte `AccountHeader::to_bytes()` (`addr[20] || be_u64(height) || hash[32]`) **in exact slice order without sorting** into a stack `Sha3_256` hasher (`0` heap allocations).
- **Cached Wire Sizes on `AccountBlock`:** `AccountBlock` caches `rlp_len: AtomicU32` and `proto_len: AtomicU32` (populated on decode or first query) so `AccountPool` and `ContentSelector` check byte budgets in `O(1)` without re-serializing blocks into throwaway `Vec<u8>`s.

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

## 6. Pillar 4 — 4-Stage Multi-Core Sync Pipeline, O(1) Materialized Indexes & Consensus Seams

### 6.1 The 4-Stage Concurrent Sync Pipeline (`crates/zenon-protocol/src/pipeline/`)

Replaces the single-peer sequential `Downloader` (`10ms`/`100ms` sleep loops + single-thread `ChainBridge` execution) with `go-zenon-v1`'s bounded 4-stage pipeline, using dedicated OS worker threads (`std::thread`) for CPU/prefetch work so Tokio network reactor tasks never stall:

```mermaid
flowchart LR
    Peers["Active P2P Peers (Dual Token Buckets)"]
    S1["Stage 1 (Tokio Async): Windowed Fetcher (4 x 512 Headers, 4096-Block Ring)"]
    C12["Bounded Channel (cap = 512 DetailedMomentums)"]
    S2["Stage 2 (NumCPU OS Threads): Stateless Pre-Verifier (Decode, Hash, Ed25519, PoW, Static ABI -> PreverifiedFlags)"]
    C23["Ordered Reassembly Buffer (cap = 512 PreverifiedMomentums)"]
    S3["Stage 3 (8 OS Reader Threads): MVCC Snapshot Prefetcher (Warms 256-Shard HotStateCache)"]
    C34["Coalesced Batch Queue (up to 256 Momentums/Batch)"]
    S4["Stage 4 (Single-Writer L1 InsertGuard): FlatOverlay + Verifier + VM + 256-Mom BatchCommitter"]

    Peers <--> S1
    S1 --> C12 --> S2 --> C23 --> S3 --> C34 --> S4
```

#### Stage 1 — Async Multi-Peer Windowed Coordinator (`pipeline/fetcher_stage.rs`)
- Finds common ancestor via binary search, then pipelines **`4 x 512` concurrent header windows** across top RTT/throughput-scored peers into a lock-free/fine-grained `4,096`-slot body assembly ring (`0` sleep-poll loops; event-driven `Notify` wakeups).
- **Inbound Per-Peer Dual Token Buckets (`request_budget.rs`):** Enforces `8,192 lookups/s` (`32,768` burst, **`8x` cost penalty on DB miss** to defeat random-hash DoS!) and `16 MiB/s` outbound reply bandwidth (`64 MiB` burst) per peer.

#### Stage 2 — Dedicated `NumCPU` Stateless Parallel Pre-Verifier (`pipeline/preverify_stage.rs`)
- Runs on `std::thread::available_parallelism()` OS threads. Decodes wire frames (if raw), computes `Momentum::compute_hash()` and `AccountBlock::compute_hash()` (recursive descendants), runs Ed25519 signature checks (enforcing **PR #350**: `pub_key.len() != 32 || sig.len() != 64` -> `SIG_INVALID`, never panic!), secp256k1/BIP-340 checks, non-spork-gated PoW (`difficulty < 1 << 63`), and static ABI unpack/repack checks.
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
- `8` OS threads acquire the latest lock-free `AtomicView<FrontierView>` snapshot (`1` atomic load, `0` mutexes) and pre-populate `HotStateCache` with positive/negative entries for every `Address`, `from_block_hash`, `[0x05]` mailbox key, and `ContractReceive` ancestor touched by the upcoming 256-momentum batch.

#### Stage 4 — Single-Writer `InsertGuard` 256-Momentum Coalesced Executor (`pipeline/commit_stage.rs`)
- Acquires `chain_insert_mu` (`L1`) once per batch (up to `256` momentums) and executes all momentums sequentially against a pooled `mom_overlay: FlatOverlay` (layered over `StateView::Staged(&committer.staged_view())`) + `BatchCommitter`:
  1. **`AccountPool` IBD Fast-Path (`uncommitted_count == 0`) & Exact Intra-Momentum Account Chaining:**
     - `AccountPool` maintains `uncommitted_count: AtomicUsize`. When `uncommitted_count == 0`, Stage 4 skips `snapshot_uncommitted`, `AccountManager` map cloning, and `AccountPool::force_add_account_block_transaction`, and consumes `PreverifiedMomentum.detailed` by value (`0` `copy_account_blocks` clones!). Read misses on `AccountPool` return a stack `StableAccountView` without mutating `managers`.
     - **Intra-Momentum Same-Address Chaining:** Within a single momentum `h_i`, multiple sequential blocks for the **same `Address`** chain directly through `mom_overlay`: each `AccountBlock` `b` (plus any `descendant_blocks`) executes in a block-scoped `block_overlay: FlatOverlay` reading `[0x03]||b.address` state from `&mom_overlay`; finalizes unprefixed `AccountBlock.ChangesHash` (`block_overlay.into_sorted_patch()`, **excluding** account `[0x00..0x02]` frontier keys) and checks `computed == b.changes_hash`; then writes `[0x03]||b.address||subkey` mutations **plus** account `set_frontier` keys (`[0x03]||addr||[0x00]`, `[0x03]||addr||[0x01]||hash`, `[0x03]||addr||[0x02]||be_u64(acct_h)` for `b` and descendants), `[0x08]||addr` ZNN balance mirrors, `[0x09]||hash -> AccountHeaderProto`, `[0x05]||hash -> be_u64(mom_h)`, and `[0x04]||to_addr` mailbox updates directly into `mom_overlay`! Thus the next block for `b.address` in `h_i` (and `apply_momentum`) observes all prior blocks' mutated state and `[0x00..0x02]` frontiers immediately. Once `Momentum.ChangesHash` is verified from `mom_overlay.into_sorted_patch()`, `mom_overlay` hands its patch to `BatchCommitter::stage_height(h_i)` (populating `StagedBatchView` for `h_{i+1}`) and calls `mom_overlay.clear()` (`0` arena reallocations).
  2. **Clean Prefix `0..i` Commit on Mid-Batch Error & Non-Blocking `ImportDeferred` Handoff:**
     - If momentum `i` (`0 <= i < N`) fails stateful verification, hits `ErrUnknownActiveSpork`, or encounters a side-chain fork, Stage 4 **flushes and commits valid prefix `0..i`** via `BatchCommitter::flush_prefix(i)` (`0` wasted work) and quarantines `batch[i].source_peer` (if attributable).
     - If `EmbeddedReceiveCache` raises `ProtocolError::ImportDeferred { until }` (30s cooldown on repeated far-ancestor `ContractReceive` reconstruction) at index `i`, Stage 4 **never calls `sleep_until` on the OS worker thread** — it commits `0..i` and sends `PipelineControl::DeferSync { peer, resume_at: until, from_height: h_i }` back to Stage 1's async Tokio coordinator, which parks only that peer/session timer asynchronously via `tokio::time::sleep_until(until)`.

---

### 6.2 O(1) Materialized In-Memory Indexes (`crates/zenon-chain/src/indexes/`)

Eliminates every O(N) storage prefix scan and disk binary search on the consensus/RPC hot path:

| Index Struct | Memory at 15M Heights | Exact Data Structure & Update Rule | Replaced v1 Bottleneck & Speedup |
|---|---|---|---|
| **`SporkIndex`** (`spork_index.rs`, `~140` LOC) | `< 4 KiB` | `frontier_mask: AtomicU64` (bitmask of enforced `ImplementedSpork`s at current frontier) + `Arc<SporkTable>` mapping `spork_id -> (activated, enforcement_height)`. Enforces **`height == 1 -> false`** and legacy **`Htlc -> BridgeAndLiquidity -> Accelerator`** implication ladder. Updated on `SporkContract` state writes & `pop()`. | Replaces `0x04\|\|0x00` DB/cache scans on every momentum & `AcknowledgementRequirement` check -> **`~3 ns` (`1` atomic load, `0` allocs)**. |
| **`TimestampIndex`** (`time_index.rs`, `~130` LOC) | `~120 MiB` (`8B x 15M`) | Append-only paged array `Vec<Box<[u64; 65536]>>` indexed by `height` storing `timestamp_unix`. Bootstrapped sequentially from `HeightLog` in `< 150 ms` on open; `push` on commit, `truncate` on `pop()`. | Replaces `MomentumStore::get_momentum_before_time` disk `MomentumProto` binary search (`~15–24` DB reads) -> **`~40 ns` RAM `partition_point` (`0` DB reads)**. |
| **`DelegationIndex`** (`delegation_index.rs`, `~380` LOC) | `~8–20 MiB` | `active_pillars: HashMap<String, PillarEntry>`, `backer_to_pillar: HashMap<Address, String>`, delegator-scoped `znn_balances: HashMap<Address, U256>`, materialized `pillar_weights: HashMap<String, U256>`, **`512`-height `VecDeque<DelegationUndo>`** ring buffer, + `4`-entry `epoch_delegations` LRU snapshot cache. Updated incrementally by inspecting `Momentum` `Patch` deltas (`PillarInfo`, `DelegationInfo`, `[0x08]\|\|backer`). | Replaces full-DB prefix scans every 300s election tick **AND** eliminates the 288-tick loop in `get_pillar_delegations_by_epoch` (`api_impl.rs:109-142`) -> **`< 20 µs` (`0` DB scans)**, proven equivalent by Bend theorem `delegation_index_matches_full_scan`. |

---

### 6.3 Four Pluggable Consensus Seams for Future Narwhal & Tusk (`ConsensusV2Spork`)

To make `zenon-rs` v2 architecture-ready for DAG-BFT (`Narwhal & Tusk` under a future `ConsensusV2Spork`) without touching `zenon-store`, `zenon-vm`, the 12 embedded contracts, or the 78 RPC endpoints later, `zenon-consensus` and `zenon-protocol` introduce four explicit zero-cost trait/adapter seams:

```rust
// Seam 1: ConsensusEngine & ConsensusSwitcher (crates/zenon-consensus/src/engine.rs)
pub trait SealVerifier: Send + Sync {
    fn verify_seal(&self, mom: &Momentum, parent: &FrontierView) -> Result<(), VerifierError>;
    fn max_reorg_depth(&self) -> u64; // 30 for LegacyDposV1; 0 (instant QC finality) for NarwhalTuskV2
}

pub trait EpochStatsProvider: Send + Sync {
    fn epoch_pillar_stats(&self, epoch: u64) -> Result<Arc<EpochStats>, StoreError>;
    fn epoch_delegations(&self, epoch: u64) -> Result<Arc<Vec<PillarDelegation>>, StoreError>;
}

// Seam 2: MempoolDisseminator (crates/zenon-protocol/src/disseminator.rs)
pub trait MempoolDisseminator: Send + Sync {
    fn broadcast_local_tx(&self, block: Arc<AccountBlock>);
    fn on_confirmed_headers(&self, headers: &[AccountHeader]);
    // GossipMempoolV1 uses eth/61 TxMsg + AccountPool;
    // NarwhalMempoolV2 swaps in /znn/narwhal/worker/1 batch certs + /znn/narwhal/primary/1 headers.
}

// Seam 3: OrderedSubDag -> DetailedMomentum Determinism Adapter (crates/zenon-consensus/src/subdag.rs)
pub struct OrderedSubDag {
    pub anchor_round: u64,
    pub timestamp_unix: u64,
    pub quorum_cert_bytes: Vec<u8>,
    pub causal_blocks: Vec<Arc<AccountBlock>>,
}
// SubDagAdapter::into_detailed_momentum deduplicates (Address, Height) keeping first-seen in causal
// order, executes the EXACT same Supervisor + MomentumVm + DynamicPlasma rules, and synthesizes a
// canonical DetailedMomentum (Momentum.version = 3, QC in seal) -> 0 changes to Store/Cache/VM/RPC!

// Seam 4: FinalityWatermark on VersionedStore (crates/zenon-store/src/versioned.rs)
// VersionedStore::set_finalized_height(h: u64) atomically advances finalized_height; reorgs clamp
// allowed rollback depth to min(seal_verifier.max_reorg_depth(), frontier_height - finalized_height)
// (formally proven in Bend suite `elections_index`: finality_watermark_clamps_reorg_depth).
```

---

## 7. Pillar 5 — Concurrency Rank Collapse (`L0`–`L7`), P2P, Pillar, Hardened RPC & Deterministic `MockNode`

### 7.1 Strict Ascending Lock Hierarchy (`L0`–`L7`), Unlock-Before-Callback Law & Lifecycle Order

`zenon-rs` v2 collapses the brittle 6-level synchronous mutex hierarchy and mixed `parking_lot` / `tokio::sync` bridges into **eight strict ascending lock ranks (`L0` outermost -> `L7` leaf)**. In `#[cfg(debug_assertions)]` builds, a thread-local `CURRENT_LOCK_RANK: Cell<u8>` asserts `prev_rank < new_rank` on every `zenon_common::sync::{Mutex, RwLock}` acquisition, turning any potential lock-order inversion into an immediate deterministic test failure:

| Rank | Lock Owner & Field | Sync Type | Protected State & Acquisition Law |
|---:|---|---|---|
| **`L0`** | `Node::lifecycle_mu` + `DirLock` | `tokio::sync::Mutex` + OS `File::try_lock` | Serializes `Node::start()`, `unwind_start()`, and `Node::stop()`. Held only during node lifecycle transitions; `unwind_start()` calls internal unlock-free helpers (never re-locking `L0`). |
| **`L1`** | `MomentumPool::chain_insert_mu` (`InsertGuard`) | `std::sync::Mutex<()>` | Single-writer canonical chain mutation token. Held **only** by Stage-4 coalesced committer, tip insert, or `PillarWorker` candidate commit (**released before P2P broadcast!**). |
| **`L2`** | `SwitcherServer::p2p_mu`, `RpcServer::sub_mu`, `PillarWorker::working_mu` | `tokio::sync::Mutex` / `std::sync::Mutex` | Subsystem slot/cutover serialization. `PillarWorker` acquires `L2` for its 10s producer slot, briefly acquires `L1` to commit its generated momentum, and **drops `L1` before broadcasting over P2P (`L3`)**. |
| **`L3`** | `PeerSet::peers_mu` -> `Peer::state_mu` | `std::sync::RwLock` -> `std::sync::Mutex` | Active P2P/protocol peer table -> per-peer head/known-LRU state. **Never** hold `L3` across `peer.disconnect()` or bounded channel sends. |
| **`L4`** | `AccountPool::ap_mu` | `std::sync::Mutex<PoolState>` | Uncommitted per-address `FlatOverlay` chains + `DynamicPlasma` state (merged into `PoolState`, eliminating the `accountPool.changes` vs `plasmaMu` ordering hazard!). |
| **`L5`** | `VersionedStore::commit_mu`, `ConsensusStore::cache_mu` | `std::sync::Mutex` (sharded) | Disk superblock commit serialization; `ConsensusStore` uses `3 x 2,016` sharded point/election `LruMap`s + `4`-entry `epoch_delegations` `LruMap` (**readers never touch `commit_mu`** — they load `AtomicView<FrontierView>` lock-free!). |
| **`L6`** | `HotStateCache` (256 shards), `SporkIndex`, `TimestampIndex`, `DelegationIndex`, `WalletManager` | Leaf `Mutex` / `RwLock` / `AtomicU64` | **Strict leaf locks:** code holding an `L6` guard **MUST NEVER** acquire any `L0`–`L6` lock (`only L7 RingLogger` permitted). `WalletManager` scrubs keys via `Zeroize` on lock/drop. |
| **`L7`** | `RingLogger` (`4,096`-slot MPSC ring) | Lock-free atomic ring | **Terminal leaf:** non-blocking atomic slot claim; safe to invoke from any rank `L0`–`L6`. (`EventPrinter` formats asynchronously via `RingLogger`, never calling `println!` under `L1`.) |

#### Mandatory Unlock-Before-Callback Law
Event hubs (`MomentumEventHub`, `ConsensusEventManager`, `SubscribeServer`, `PeerSet`) store `Arc<[Arc<dyn Listener>]>` slices (copy-on-write on rare register/unregister), clone the `Arc` pointer in `O(1)`, **drop all locks**, and only then dispatch notifications. No lock in `MomentumPool`, `AccountPool`, `Consensus`, or `PeerSet` is ever held across listener callbacks, socket `.await` writes, or blocking channel sends.

#### Deterministic `Start` & `Stop` Ordering (Including 5-Second Graceful RPC Drain!)
- **Startup (`Node::start`):**
  1. Acquire exclusive `DirLock` (`<DataDir>/.lock` via `File::try_lock()`) + verify no legacy LevelDB (`MANIFEST-*`/`*.ldb`) or v1 `fjall` (`keyspaces/`) files exist in `<DataDir>`.
  2. Raise process `RLIMIT_NOFILE` to `>= 2,048` (`min(hard_limit, 16_384)` on macOS/Linux).
  3. Start `RingLogger` background flusher.
  4. Open `zenon-store` (`StateBackend` + `HeightLog` crash reconciliation) -> initialize `Chain` (`Genesis`, `SporkIndex`, `TimestampIndex`, `DelegationIndex`, fail-closed startup check for unimplemented active sporks).
  5. Start `Consensus` -> `WalletManager` -> `SubscribeServer` & `RpcServer` (`:35997` HTTP, `:35998` WS) -> `PillarManager`.
  6. Start **`ProtocolManager` + `SwitcherServer` (`:35995` P2P) LAST** so inbound peers never hit uninitialized subsystems.
- **Shutdown (`Node::stop` — Reverse Order with RPC Pre-Close Drain):**
  1. Stop `PillarManager` (cancel active slot & join worker task).
  2. **Gracefully stop `RpcServer` & `SubscribeServer` with a `5s` bounded drain timeout BEFORE closing storage** — stops accepting new HTTP/WS requests, cancels subscriptions, and waits up to `5s` for in-flight RPC handlers to drop their `FrontierView` snapshots so no handler ever reads a closed DB!
  3. Stop `ProtocolManager` (terminate 4-stage pipeline, drain OS worker pools) -> stop `SwitcherServer` & flush `AtomicSnapFile` (`peerDB`/`nodeDB`).
  4. Stop `Consensus` -> close & `Zeroize` `WalletManager`.
  5. Flush & close `Chain` / `zenon-store` (draining 2-phase QSBR pending snapshots).
  6. Flush & join `RingLogger` -> release `DirLock`.

---

### 7.2 `zenon-p2p` Architecture Upgrade & Post-`Libp2pSpork` Transport Spec

1. **Zero-`BoxFuture` Transport & Unified `ProtoRw` (`crates/zenon-p2p/src/proto_rw.rs`):**
   - Replace trait-object `BoxFuture<'_, ...>` per-frame heap allocations (`server.rs:14-32`, `message.rs:176-249`) with native Rust 1.90 `async fn` in internal traits + a concrete `FrameIo` enum (`LegacyRlpx(RlpxIo)` | `ModernStream(LengthPrefixedIo)` | `TestPipe(MsgPipeRw)`).
   - **Delete copy-pasted `ProtoRw` & redundant Go `wstart`/`werr` token channels** (`legacy/peer.rs:142-255` and `libp2p/peer.rs:70-186`): a single shared `ProtoRw` acquires `writer_mu: tokio::sync::Mutex<FrameWriter>` directly (`-2` channel roundtrips and `-1` async mutex per outbound P2P frame!).
2. **Transport-Neutral `PeerIdentity` & Preserved DevP2P Hardening:**
   - Replace leaky 64-byte secp256k1 `discover::Node` on `p2p::Server`/`Peer` with `PeerIdentity { id: PeerKey, endpoint: SocketAddr, transport: TransportKind }`.
   - Preserve 100% of DevP2P security & wire rules: `handshakeFrameSize = 2,057B` verifying egress/ingress MAC **before** decrypting frame length, stack-cloned `Sha3_256` running MACs (`0` allocs), disconnect code `0x0c` (`DiscSubprotocolError`), and PR #353 `enode://` validation.
   - Preserve outbound per-peer `BroadcastQueue` (`1,024` messages / `16 MiB` byte budget: `TxMsg` overflow disconnects peer with `DiscUselessPeer`; momentum overflow drops message **without** marking hash known).
3. **Event-Driven Zero-Gap `SwitcherServer` Cutover (`crates/zenon-p2p/src/switcher/`):**
   - Deletes the `1s` timer-polling loop (`switcher/server.rs:367-495`). Subscribes directly to `SporkIndex::watch_libp2p_activation()` (`tokio::sync::watch`).
   - On activation at `Libp2pSpork` `enforcement_height`: pre-builds `ModernServer` state (loading `PeerDb` `AtomicSnapFile` and secp256k1 identity), **stops `LegacyServer` OUTSIDE `p2p_mu`** so TCP/UDP `:35995` unbinds cleanly without blocking readers, binds `ModernServer` on `:35995`, and atomically swaps `AtomicView<ActiveBackend>` (`< 5 ms` transition window).
4. **Post-`Libp2pSpork` Wire-Exact Transport Specification (Accepted `D2 = P2P-A`, `~2,060` LOC in `crates/zenon-p2p/src/modern/`, `0` Extra Crates):**
   - **Why Purpose-Built Over `rust-libp2p` (L1 Precedent):** Following the same systems rationale as **Polkadot/Parity's `litep2p`** (which replaced `rust-libp2p` in the Polkadot SDK), **Reth**, and **Commonware**, Zenon's post-`Libp2pSpork` network uses **zero** Gossipsub, QUIC, Relay, AutoNAT, WebRTC, or Bitswap — only stream-oriented `/znn/eth/1` and `/znn/kad/1.0.0` (`FIND_NODE`) plus `/ipfs/id/1.0.0` and `/ipfs/ping/1.0.0` over `TCP + /multistream/1.0.0 + Noise XX + /yamux/1.0.0`. Implementing this exact surface directly eliminates `rust-libp2p`'s `349`-crate (`76%` lockfile) footprint and `4,158` LOC of `SwarmShared` adapter glue (`zenon-p2p/src/libp2p/server.rs`).
   - **Primary Implementation Modules (`P2P-A`):**
     - `multistream.rs` (`~120` LOC): `/multistream/1.0.0` varint-length-prefixed `\n`-terminated protocol negotiation (`ls` / exact match / `na`).
     - `chacha20poly1305.rs` (`~160` LOC) + `noise_xx.rs` (`~350` LOC): `Noise_XX_25519_ChaChaPoly_SHA256` 3-message handshake (`-> e`, `<- e, ee, s, es + payload`, `-> s, se + payload`) using `curve25519-dalek` Montgomery X25519, `sha2::Sha256` HKDF, our hand-rolled ~160-LOC RFC 8439 `ChaCha20-Poly1305` AEAD (§3.3.10, `0` extra crates), and `libp2p` `NoiseHandshakePayload` protobuf (`PublicKey { Type = Secp256k1 (2), Data = compressed_33B }` + ECDSA signature over `"noise-libp2p-static-key:" || static_x25519_pub`), deriving exact `PeerId` (`0x00 || 0x25 || PublicKeyProto` identity multihash!).
     - `yamux.rs` (`~650` LOC): `/yamux/1.0.0` 12-byte big-endian frame header (`version=0, type, flags, stream_id, length`), `256 KiB` initial stream flow-control windows with `WindowUpdate` backpressure, `Ping`/`GoAway`, max `256` concurrent streams/peer.
     - `protocols.rs` (`~780` LOC): `/ipfs/ping/1.0.0` (32B echo), `/ipfs/id/1.0.0` / `/znn/id/1.0.0` (`Identify` protobuf), `/znn/kad/1.0.0` (Kademlia `FIND_NODE` protobuf RPC + 256 k-buckets, `alpha = 3`, `k = 20`), and `/znn/eth/1` (`[be_u32(code) || be_u32(len) || RLP(payload)]`). Enforces `maxPeers = 60`, `reservedOut = 16`, `maxInPerOrigin = 11` per `/16` IPv4 or `/48` IPv6 subnet, and existing hand-rolled UPnP/NAT-PMP.
   - **Explicit Phase 6 Interop & Flow-Control Verification Focus:** Dedicated differential & stress tests validate **(a) Yamux `256 KiB` window flow control** (`WindowUpdate` replenishment thresholds, multi-window `<= 10 MiB` RLP body transfers without head-of-line deadlock, `SYN`/`FIN`/`RST` half-close state machine, and rogue `GoAway`/zero-window slow-loris peers) and **(b) `go-libp2p-kad-dht` `FIND_NODE` interop** (exact protobuf `Message` wire encoding, 256-bit SHA-256 XOR closeness routing, `alpha = 3` iterative lookup convergence, and `k = 20` `Peer` multiaddr synthesis against live `go-zenon` and `go-zenon-v1` nodes).
   - *Contingency Reference — Non-Selected Option P2P-B:* `ModernBackend` isolates `crates/zenon-p2p/src/modern/` cleanly so trimmed `rust-libp2p` (`0.54`, without `upnp`/`autonat`/`macros`) remains a non-selected contingency reference with zero `zenon-protocol` surface impact.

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
4. **Hardened Lock-Free JSON-RPC 2.0 Dispatcher (`crates/zenon-node/src/rpc/`):**
   - Deletes the 7,135-LOC Go-port RPC/HTTP stack (`axum` + `tokio-tungstenite` + `reqwest` + `raw.rs` + `client.rs` server-mux), replacing it with `~1,800` LOC of clean typed method dispatch over our minimal HTTP/1.1 (`:35997`) & RFC 6455 WS (`:35998`) transport (§3.3.7):
   - **Zero `spawn_blocking` on Read RPCs:** All 70+ read-only RPC methods (`ledger.*`, `embedded.*`, `stats.*`) execute directly in-memory against lock-free `AtomicView<FrontierView>`, `HotStateCache`, and O(1) indexes (`SporkIndex`, `TimestampIndex`, `DelegationIndex`) in microseconds (`0` `spawn_blocking` thread hops, `0` `catch_unwind`!). Batch requests execute up to `64` items concurrently while enforcing the **`1,000`-item batch cap** and **`25,000,000`-byte (`25 MB`) batch response size cap** (returning `-32003` on overflow).
   - **100% JSON Schema Quirk Preservation:** Preserves all 15 namespaces / 78 methods, `"usedPlasma"`, `"timestamp"`, `"projectID"`, `"exceptedBlockNum"` (intentional `go-zenon` spelling in `EpochPillarStats`), PascalCase `PlasmaVariables` & `TimeChallengeInfo`, `"data":""` empty-slice normalization, and `omitempty` strictly on `DetailedMomentumList.more` only.
5. **`libznn` FFI Safety (`crates/zenon-app/src/libznn.rs`):**
   - `RunNode`, `RunNodeWithConfig`, and `StopNode` catch fatal node halts (`ErrUnknownActiveSpork`, `ErrCanonicalStateUncertain`) via `NodeFatalPolicy::ReturnError` and return C error codes cleanly without ever calling `std::process::exit` inside an embedded desktop/mobile host process (`NodeFatalPolicy::ExitProcess(2)` is wired exclusively in `src/bin/znnd.rs`).
6. **Deterministic `MockNode` (Deleting Log-Scraping & Double VM Execution in `zenon/mock/zenon.rs`):**
   - Replaces the 1,474-LOC `MockZenonImpl` (which omitted `Verifier`/`ChainBridge`/`ProtocolManager`, scraped `tracing` debug strings via `MockTracingSubscriber`, and **executed `supervisor.generate_auto_receive` twice** per contract call!) with `MockNode` wrapping the **real `Zenon` engine** over in-memory `zenon-store` + `MockClock` + `Arc<ProtocolParams>`.
   - `Broadcaster::create_account_block` and `PillarWorker` return a typed `ExecutionReceipt { send_hash: Hash, receive_hash: Option<Hash>, vm_error: Option<VmError> }`, giving `MockNode::call_contract` exact typed contract error assertions with single execution and zero global log subscribers.

---

## 8. Non-Negotiable Consensus Parity Invariants & 11-Suite Formal Verification Upgrade

### 8.1 Master Consensus Parity Checklist (Zero Regressions Permitted)

Every single phase PR MUST preserve 100% byte-for-byte parity on all protocol invariants below:

| Domain | Non-Negotiable Invariant (`go-zenon/dev` @ `175f3056` + PRs #339, #344, #346, #347, #350, #353) |
|---|---|
| **Protobuf Wire** | 4 schemas with exact tags: **`AccountBlockProto` skips tag `16`** (`15: fusedPlasma`, `17: difficulty`); `ProducerDetailProto.{factualNum,expectedNum}` use **`fixed32` (wire type 5)**; `AccountBlockProto.amount` = 32B BE left-padded (`>=2^256` un-truncated, `0 -> [0;32]`); `ConsensusPointProto` & `PillarDelegationProto` weights = **minimal BE** (`0 -> []`); `ConsensusPointProto.{prevHash,endHash}` decode `[] -> Hash::ZERO` (all other `HashProto`/`AddressProto` require exact `32B`/`20B`); deterministic `Point.content` sorted by `name`; iterative `MAX_DESCENDANT_DEPTH = 10_000`. |
| **RLP & P2P Wire** | Iterative stack-safe RLP (`<= 10 MiB`); `AccountHeader` = nested `[Addr[20], [Hash[32], Height]]`; `Nonce` = `[[8B]]` (`0xc9 0x88 \|\| 8B`); `Amount` = minimal unsigned BE (`0 -> 0x80`, negative rejected); `Momentum` omits `Timestamp`/`producer` & trims trailing `0` `NextFusionPrice`/`NextWorkPrice`; `DetailedMomentum` rejects `0x80` nil; `/znn/eth/1` = `[be_u32(code) \|\| be_u32(len) \|\| RLP]`; `/znn/kad/1.0.0` DHT. |
| **JSON Wire** | Iterative `MAX_DESCENDANT_DEPTH = 10_000`; `MAX_AMOUNT_DIGITS = 77` pre-parse guard; `"data":""` empty normalization (`DetailedMomentum` rejects `null` entries in `accountBlocks`); Unicode simple case-folding (`K -> k`, `ſ -> s`, last-key-wins); `"exceptedBlockNum"` preserved. |
| **Preimage Hashes** | `HashHeight.bytes()` (40B) = `hash[32] \|\| be_u64(height)` vs **`AccountHeader.bytes()` (60B) = `addr[20] \|\| be_u64(height) \|\| hash[32]`**; empty `data`/`descendants`/`content` hash to **`SHA3_256(b"")` (`a7ffc6f8...`), NEVER `Hash::ZERO`**; `Momentum::compute_hash` hashes `content` **in exact list order without sorting** and includes `next_fusion_price`/`next_work_price` **ONLY when `version >= 2`**. |
| **`ChangesHash` & Keys** | `SHA3_256(Patch::dump())` matches `goleveldb.Batch.Dump()` (`0x01 \|\| uvarint(\|k\|) \|\| k \|\| uvarint(\|v\|) \|\| v` Put, `0x00 \|\| uvarint(\|k\|) \|\| k` Delete); per-block overlay keys sorted lexicographically (`AccountBlock.ChangesHash` excludes `[0x00..0x02]`; `Momentum.ChangesHash` includes `[0x03]\|\|addr` sub-patches *with* account `[0x00..0x02]`, excludes momentum top-level `[0x00..0x02]`). |
| **`le_u64` vs `be_u64` Keys** | **`RewardDepositHistory` (`[132] \|\| addr[20] \|\| le_u64(epoch)`)** and **`PillarEpochHistory` (`[0x05] \|\| le_u64(epoch) \|\| name`)** use **Little-Endian `u64` (`to_le_bytes()`)**! **`PillarEpochTerms` (`[0x06] \|\| SHA3_256(name) \|\| be_u64(effective_epoch)`)**, `bridge`, `chain`, `cache`, and `consensus` use **Big-Endian `u64` (`to_be_bytes()`)**. |
| **`ChainCache` Semantics** | `CacheExtractor::delete` writes a **present 0-byte value** (`[0x01]` 1-byte tag in `ChainCache` B+Tree table) shadowing prior heights `< h`, whereas `pop()` and `prune_account_cache` issue physical B+Tree deletes (`NotFound`). |
| **Zenon ABI & PR #339** | Selectors = **FIPS-202 `SHA3-256[0..4]`**; `int` widths `> 64` (`int256`) unpack **unsigned**; dirty padding ignored on scalars/addr/zts/`bytesN` **except `bool`** (strict); `T[N]` of dynamic `string[N]`/`bytes[N]` encodes **inline without outer offset word**; Issue #269 cumulative `decoded <= output.len()` aliasing guard; PR #339 post-DP trailing bytes -> `ErrABDataTrailingBytes`, non-canonical padding -> `ErrABHashInvalid` pre- and post-DP. |
| **Crypto & PRNG** | `Sha3_256` (`0x06`) vs `Keccak256` (`0x01`) strict domain separation; Bech32 encode (`1`), decode Bech32 (`1`) + Bech32m (`0x2bc830a3`) + `convert_bits(5,8,pad=true)`; Ed25519 cofactorless RFC 8032 + PR #350 (`len(pub)!=32 -> ErrMSignatureInvalid`) + PTLC ZIP-215 & `[8]P != O`; secp256k1 **high-$S$** recovery (`recid 0..=3`, `header.wrapping_sub(31)`); BIP-340 **`verify_raw` 32B digest**; Base64 `\r\n` strip + trailing pad bits; Argon2id `0..7B` salts; `GoRandV1` 607-tap PRNG (`Perm(n)` consumes 1 tap at `i=0`). |
| **Math, PoW & Sporks** | `I512::floor_div` (`Div` toward $-\infty$) in `dp::next_resource_price` vs `trunc_div` (`Quo`) in `pow`; `low_u64` wraparound; **Height-1 rule** (`is_spork_active(1) == false`); legacy ladder `Htlc -> BridgeAndLiquidity -> Accelerator`; `ReceiverMismatchEnforcementHeight = 10_109_240` (`chain_id == 1` only); `CommunitySporkAddress` windows `[10_109_240, 13_243_712)` & `[14_567_887, 19_791_986)`; `contractReceiveRules >= 14_567_887`; swapped chain-ID verifier sentinels; PR #346 unsigned vs legacy `>= 2^63` PoW; PR #347 `ChangeTssECDSAPubKey` curve check & `<65B` pre-DP vs `65B` post-DP; Issue #271 `EmbeddedRefundSpork`. |

---

### 8.2 Upgrading `test/bend/` From 4 Suites (`160` Laws) to 11 Phase-Scoped Suites (`300` Laws, `195` Mutants, `48` Overlay Faults)

In `zenon-rs` v1, `test/bend/` covers only 4 rules (`ledger`, `escrow`, `plasma`, `rewards` = `160` laws) and requires building the entire `zenon-node` (`MockZenon`) binary before any trace can execute, while embedding 21 `#[cfg(feature = "bend-faults")]` hooks directly inside `crates/zenon-vm/src/`.

`zenon-rs` v2 upgrades `test/bend/` to `go-zenon-v1`'s complete **11-suite formal verification matrix (`300` universal laws, `195` witnessed mutants, `48` node fault injections)**, verified by **Bend 2.0.40 (`--check-only`) + Lean 4.34.0 BendTT kernel (`--verdict`, zero `@unsafe` / `?TODO`)**:

| # | Bend Rule Suite | Target Layer / Phase | Laws | Witnessed Mutants | Overlay Faults | Core Proven Protocol & Architecture Invariants |
|---:|---|---|---:|---:|---:|---|
| 1 | **`arith_abi`** *(New)* | `L0`–`L2` (Phase 0) | `18` | `12` | `4` | `U256`/`I512` `floor_div` vs `trunc_div`, `low_u64` wrap, Bech32 `pad=true` 5-to-8 bit conversion, Issue #269 ABI aliasing bound & PR #339 canonical repack |
| 2 | **`storage_overlay`** *(New)* | `L1`/`L4` (Phase 1) | `24` | `16` | `5` | `FlatOverlay` nested `save`/`reset` undo-log exactness, lexicographic `ChangesHash` sort, `BatchCommitter` in-RAM `rb_patch` left-inverse across native `Delete`, `ChainCache` 1-byte empty-value baseline prune, `HotStateCache` rewind |
| 3 | **`plasma`** *(Existing)* | `L3`/`L6` (Phase 2/5) | `54` | `37` | `4` *(of 7)* | QSR fusion conservation/caps, Submit vs Confirm vs Tick per-address skip (`content_selector.go:325`), PR #346 unsigned/legacy PoW monotonicity, Euclidean `dp::next_resource_price`, `DynamicPlasmaSpork` height-1 & delay gates |
| 4 | **`pool_recency`** *(New)* | `L4` (Phase 2) | `20` | `14` | `3` *(of 7)* | `AccountPool` same-height `<` hash replacement spending once, atomic `ContractReceive`+descendant batch pop/rebase, `AcknowledgementRequirement` window & `uncommitted_count == 0` IBD fast-path equivalence |
| 5 | **`elections_index`** *(New)* | `L4`/`L5` (Phase 3) | `22` | `15` | `4` | **Master equivalence theorem `delegation_index_matches_full_scan`** across arbitrary transfers/delegations/revocations/reorgs + **`finality_watermark_clamps_reorg_depth`** (`min(30, frontier - finalized)`) |
| 6 | **`ledger`** *(Existing)* | `L6` (Phase 4/5) | `20` | `16` | `3` *(of 10)* | Value conservation (`Bal.sum + Sends.pending`), overspend refusal, receive-once, recipient rule, confirmation & monotonic height checks |
| 7 | **`rewards`** *(Existing)* | `L6` (Phase 5) | `53` | `31` | `7` *(of 10)* | Zero-lock delegation conservation, epoch snapshot settlement, `<=100` split & `EpochRewardTermsSpork`, Pillar `produced/expected`, Sentinel strict `> 90%` uptime, `max_ep_per_call = 50` post-DP cap, isolated `Collect` |
| 8 | **`escrow`** *(Existing)* | `L6` (Phase 5) | `33` | `17` | `9` *(of 11)* | HTLC/PTLC/Stake/Fusion payout-once, non-overlapping expiry windows, pre-DP `Cancel` vs post-DP `Reclaim` (`ErrStakeAlreadyRevoked`), exact status-2 VM rollback refunds (`EmbeddedRefundSpork`) |
| 9 | **`bridge_swap`** *(New)* | `L6` (Phase 5) | `22` | `15` | `2` *(of 11)* | Bridge `t`-of-`n` guardian majority fix (post-DP), `TimeChallenge` delay windows, PR #347 `ChangeTssECDSAPubKey` curve/padding rules, `Wrap`/`Unwrap` nonce uniqueness & `Swap` claim-once conservation |
| 10 | **`sync_reorg`** *(New)* | `L2`/`L7` (Phase 6) | `18` | `12` | `4` | **`parallel_preverify_matches_serial`** (exact sentinel error precedence under `PreverifiedFlags`), `UncommittedBodyError` anti-poisoning, strict `>` 30-block reorg & prefix `0..i` batch commit + uncommitted restoration |
| 11 | **`selector_rpc`** *(New)* | `L8`/`L9` (Phase 7) | `16` | `10` | `3` | `ContentSelector` all 5 budgets, atomic contract-receive+descendant inclusion, `>` vs `<` hash tie-break polarity, and JSON-RPC `25 MB` batch response cap (`-32003`) |
| **Total** | **11 Suites** | **Layers `L0`–`L9`** | **`300`** | **`195`** | **`48`** | **100% Lean 4.34.0 `--verdict` kernel-checked, `0` `@unsafe`, `0` `?TODO`, 100% mutant & fault catch rate** |

#### Migrating `bend-faults` Out of Production Source Into Transient Source-Overlay Mutations (`test/bend/node_faults.py`)
- **Zero Production Fault Code:** Delete `crates/zenon-vm/src/bend_faults.rs`, all 21 `#[cfg(feature = "bend-faults")]` blocks in `zenon-vm`, the `bend-faults` feature from `zenon-vm/Cargo.toml` and `zenon-node/Cargo.toml`, and `BEND_FAULTS_COMPILED_IN`! Production `crates/**` ships **zero fault-injection code**.
- **How `node_faults.py` Transient Source-Overlay Works in Rust:**
  1. `node_faults.py` materializes a lightweight hardlink/copy source mirror under `test/bend/.scratch/overlay-ws/` pointing `CARGO_TARGET_DIR` at a shared `test/bend/.scratch/target-faults/` incremental build cache.
  2. Each of the 48 fault specifications in `node_faults.py` declares `(fault_name, crate_rel_file, exact_unique_anchor_snippet, mutated_snippet_emitting_armed_marker, target_test, expected_diff_tuple)`.
  3. Because Cargo caches all unchanged upstream dependencies in `target-faults/`, mutating 1 line in e.g. `zenon-vm` or `zenon-store` incrementally recompiles only that leaf crate + test binary in `~1.5–3.0s`, emits `bend-fault-armed: <fault-name>` via the test-thread registry inside `test/bend/.scratch/overlay-ws/`, and verifies exact `(scenario, node_line, model_line)` diff equality!
  4. **100% `run.sh` Backward Compatibility:** `crates/zenon-node/tests/bend_laws.rs` retains all 10 existing top-level `NODE_TESTS` and 8 `EXHAUSTIVE_TESTS` names alongside the 7 new suite top-level tests and exact `--show-output` markers (`bend-diff:`, `bend-check:`, `bend-unreadable:`, `bend-fault-armed:`, `exhaustive:`).

---

### 8.3 The 5-Gate Phase & Release Acceptance Protocol (+ 12 Fuzz Targets)

Under accepted topological bottom-up migration (**`D4 = Option E-A`**), **Phases `0..6` enforce Gates 1–3 across the migrated crate prefix `L0..Lk`** (`cargo check/clippy/test -p <crate>` for every crate in `L0..Lk` + layer-local Bend 2.0.40 proof & trace runners that execute directly against `zenon-common`/`zenon-abi`/`zenon-store`/`zenon-chain`/`zenon-consensus`/`zenon-vm`/`zenon-protocol` without needing `zenon-node`!), and **Phases `7..8` enforce all 5 Gates across the entire `--workspace`**:

1. **Gate 1 — Build, Lint, Strict DAG & Dependency Budget:**
   - `cargo fmt --all -- --check`
   - Phases `0..6`: `cargo clippy -p <migrated_L0..Lk> --all-targets -- -D warnings`; Phases `7..8`: `cargo clippy --workspace --all-targets -- -D warnings`
   - `python3 scripts/check_dag.py` (`cargo metadata --no-deps` strict `rank(dep) < rank(crate)` across prod **and** dev deps; in Phases `7..8`, asserts `15` direct `[workspace.dependencies]`, `Cargo.lock` external crate count `<= 60` (`~56` target), and **`0` duplicate crate versions**; GitHub Actions full-SHA pin check).
2. **Gate 2 — Differential Golden-Vector & Coverage-Guided Fuzz Parity:**
   - Phases `0..6`: `cargo test --locked -p <migrated_L0..Lk>` against all `testdata/vectors/*.json` suites for `L0..Lk`; Phases `7..8`: `cargo test --locked --workspace` (all 13 `testdata/vectors/*.json` suites from `tools/go-oracle/` with `0` `#[ignore]` tests).
   - **12 `cargo-fuzz` / property targets** (`protowire_nom`, `rlp_nom`, `json_nom`, `zenon_abi`, `bech32_base64`, `uint256_div`, `patch_dump`, `state_backend_ops`, `http_ws_rpc`, `rlpx_frame`, `noise_yamux`, `preverify_equiv`).
3. **Gate 3 — Formal Verification (`test/bend/run.sh`):**
   - Bend 2.0.40 `--check-only` + Lean 4.34.0 `--verdict` (`ALL PROOFS CHECK` across all unlocked suites up to `300` laws), `100%` of `195` witnessed mutants `caught`, layer-local trace runners in Phases `0..6`, and full `48` source-overlay node faults + sharded `DEPTH=4 SHARDS=6` exhaustive search in Phases `7..8`.
4. **Gate 4 — `SIGKILL` Crash-Durability Chaos & 100k-Momentum Live Alphanet Replay (Phase 1 unit store chaos + Phase 8 full `znnd`):**
   - Subprocess chaos test spawning `znnd`, feeding momentums + random `kill -9` (`SIGKILL`) at arbitrary points during `BatchCommitter` flush, restarting `znnd`, and asserting **`0` lost committed momentums, `0` corrupt superblocks/segments, and `nom == cache == consensus` frontier equality**.
   - 100,000-momentum Alphanet archive replay asserting **100% identical `Momentum.Hash` and `Momentum.ChangesHash` at every height**.
5. **Gate 5 — 3-Way 6-Node `mixed-testnet-fuzzer` & Full Alphanet Genesis-to-Tip Benchmark (Phase 8):**
   - 6-node cluster (`2 go-zenon/dev + 2 go-zenon-v1 + 2 zenon-rs v2` + cold syncers + rogue `/znn/eth/1` peer) passing all 10 adversarial phases (DevP2P -> live `Libp2pSpork` cutover, Dynamic Plasma v1->v2, all 12 contracts, 240 ABI mutations, double-spend races, rogue wire attacks, `SIGKILL` recovery, 3v3 partition reorgs, cold sync, unknown-spork halt at `enforcementHeight - 1`).
   - Live Alphanet `1 -> tip` (`14.8M+`) sync achieving **`>= 6,000 mom/s` sustained** (`< 30 min` total wall-clock) with `0` consensus diffs.

---

## 9. Phased Implementation Roadmap (Phases 0–8)

Following Accepted Decision **`D4 = Option E-A` (`spec/10` Bun Lesson #1)**, implementation proceeds strictly bottom-up (`L0 -> L9.5`) across **9 self-contained, phase-gated PRs (`Phases 0–8`)**, pairing each phase with `1 Implementer + 2 Adversarial Reviewers + 1 Fixer`. **Mechanical `Cargo.toml` Rule:** Each migrated crate drops superseded 3rd-party dependencies from its own `crates/<name>/Cargo.toml` in its phase, while root `[workspace.dependencies]` deletes each external crate **in the exact phase where its LAST consumer crate is migrated** — driving the locked trajectory **`53 -> 47 (P0) -> 48 (P1) -> 48 (P2) -> 47 (P3) -> 47 (P4) -> 45 (P5) -> 41 (P6) -> 15 (P7)`** while keeping `cargo metadata` valid at every commit!

```mermaid
flowchart LR
    P0["Phase 0 (L0-L2): Foundation Math, Codecs & Wallet Primitives"]
    P1["Phase 1 (L1): zenon-store (HeightLog + redb 5.0 CoW B+Tree + FlatOverlay + HotStateCache + BatchCommitter)"]
    P2["Phase 2 (L3-L4): zenon-pow & zenon-chain (O(1) Indexes, IBD Fast-Path, Coalesced Cache)"]
    P3["Phase 3 (L5): zenon-consensus (DelegationIndex Wiring & 4 Narwhal/Tusk Seams)"]
    P4["Phase 4 (L6a): Type-Safe Errors (0 deal_with_err / catch_unwind) & Ordered Verifier"]
    P5["Phase 5 (L6b-L6.5): Typestate VmContext, Immutable ValidateSendBlock, 12 Contracts & Genesis"]
    P6["Phase 6 (L2/L7): P2P Modernization (P2P-A Wire-Exact Stack + Switcher) & 4-Stage Sync Pipeline"]
    P7["Phase 7 (L8-L9.5): Pillar Max-Heap Selector, Minimal HTTP/WS RPC, FFI & MockNode"]
    P8["Phase 8 (All): 11-Suite Bend Overlay Cutover, Docs/Docusaurus Sync & 5-Gate Benchmark"]

    P0 --> P1 --> P2 --> P3 --> P4 --> P5 --> P6 --> P7 --> P8
```

### Detailed Work-Package Breakdown by Phase

| Phase | Layer & Migrated Crate Prefix | Key Engineering Deliverables *(Cross-Ref to `go-zenon-v1` 8-Stage)* | Root `[workspace.dependencies]` Evictions *(Locked `53 -> 15` Trajectory!)* | Phase Gate (`L0..Lk` Prefix -> Full Workspace in P7) |
|---|---|---|---|---|
| **Phase 0**<br>*Foundation, Math & Codecs* | `L0`–`L2`: `zenon-common`, `zenon-abi`, `zenon-nom`, `zenon-wallet` *(+ dead-dep trim in `node`/`app`)* | 1. Delete 0-import `tower`/`tower-http` lines from `zenon-node/Cargo.toml` & dead `clap` fns from `zenon-app`.<br>2. Implement stack `U256`/`U512`/`I512`/`WireUint` (`trunc_div` vs `floor_div`), `[u8; 306]`/`[u8; 176]` stack `ComputeHash`, cached `rlp_len`/`proto_len` *(Stage 7 math/hash)*.<br>3. Implement `protowire`, canonical RLP, Bech32/Bech32m (`pad=true`), `hex`, Go `base64`, `ripemd160`, `blake2b`, `bip39`, 7 ASCII validators, `std::sync` wrappers, `CancellationToken`, `TaskGroup`, `LruMap`, `AtomicView`, `RingLogger`, `DirLock`, `define_error!`.<br>4. Evict superseded deps from `common`/`abi`/`nom`/`wallet` manifests (`D3 = C-A`). | **Net `-6` (`53 -> 47`)**: `-7` (`prost-build` [0 users], `tower` & `tower-http` [0 `.rs` imports], `clap` [dead `app` fns], `argon2` [`wallet`], `blake2` [`common`], `bech32` [`common`]) `+1` (`getrandom`) | `cargo test -p {zenon-common,zenon-abi,zenon-nom,zenon-wallet}` + golden vectors + layer-local **Bend Suite #1: `arith_abi` (`18` laws, `12` mutants, `4` faults)** |
| **Phase 1**<br>*`zenon-store` & MVCC Engine* | `L1`: new `crates/zenon-store` (replacing `zenon-common::db`) | 1. Build `HeightLog` (`256 MiB` segments + `16B/h` index, `1.0x` amp, `O(1)` `pread`/`ftruncate`).<br>2. Build `AtomicSnapFile` (`.tmp -> fsync -> rename`).<br>3. Build unified 5-table CoW B+Tree `StateBackend` via `RedbEngine` (`redb 5.0`, Accepted `D1 = S-B`), native `NomState` deletes + 1-byte `ChainCache` `PreserveEmptyValues` tag *(Stage 1 + Stage 3)*.<br>4. Build lock-free `FlatOverlay` (`Option<ValueSpan>`, `StateView::Staged`, `HistoricalView`), 256-shard `128 MiB` `HotStateCache` *(Stage 4)*, and 256-height `BatchCommitter` (`fdatasync` + `AtomicView<FrontierView>` QSBR) *(Stage 2)*. | **`+1` (`47 -> 48`: `+redb`)** *(Note: `fjall` stays in root `Cargo.toml` until its final consumer `zenon-node` migrates in Phase 7!)* | `cargo test -p zenon-store` + `patch_db.json` vectors + `SIGKILL` store chaos + layer-local **Bend Suite #2: `storage_overlay` (`24` laws, `16` mutants, `5` faults)** |
| **Phase 2**<br>*PoW, Chain, Pools & O(1) Indexes* | `L3`–`L4`: `zenon-pow`, `zenon-chain` | 1. Port `zenon-pow` & `DynamicPlasma` onto `U256`/`I512` (`floor_div` vs `u128`/`i128` PoW); remove `zenon-wallet` from `zenon-pow`.<br>2. Rewire `MomentumStore`, `AccountStore`, `Mailbox`, `ChainCache` (`add_coalesced_batch` + `16,384` `last_plasma` LRU) onto `zenon-store` (`0` `Arc<dyn Db>`).<br>3. Build O(1) **`SporkIndex`**, **`TimestampIndex`**, and **`DelegationIndex`** (`512`-height undo ring) *(Stage 6)*.<br>4. Upgrade `AccountPool` (`ap_mu` rank `L4`, `uncommitted_count == 0` IBD fast-path, `StableAccountView`, explicit batch IDs) *(Stage 7)*. | **`0` (`48 -> 48`)**: per-crate manifest evictions of `fjall`, `prost`, `num-*`, `parking_lot`, `lru`, `tracing`, `thiserror` from `zenon-pow` & `zenon-chain` (`48` root deps) | `cargo test -p {zenon-pow,zenon-chain}` + `pow_dp.json`, `chain.json` + layer-local **Bend Suites #3 (`plasma`) & #4 (`pool_recency`: `20` laws, `14` mutants)** |
| **Phase 3**<br>*Consensus & DAG-BFT Seams* | `L5`: `zenon-consensus` | 1. Wire `ElectionManager`, `Points`, and `ConsensusApi` (`get_pillar_delegations_by_epoch` `0`-loop lookup!) to `DelegationIndex`, `TimestampIndex`, and `zenon-store` `Consensus` table (`3 x 2,016` sharded LRUs, rank `L5`).<br>2. Replace dedicated OS `Condvar` thread with structured timer/task; retain `GoRandV1` (`Perm(n)` `i=0` tap).<br>3. Implement the **4 Pluggable Consensus Seams** (`SealVerifier`/`ConsensusSwitcher`, `MempoolDisseminator`, `OrderedSubDag -> DetailedMomentum` adapter, `FinalityWatermark`). | **`-1` (`48 -> 47`: `-prost` — `consensus` was last of `[common, nom, chain, consensus]`!)** | `cargo test -p zenon-consensus` + `consensus.json` + layer-local **Bend Suite #5: `elections_index` (`22` laws, `15` mutants, `4` faults)** |
| **Phase 4**<br>*Type-Safe Errors & Verifier* | `L6a`: `zenon-abi` (defs), `zenon-vm::verifier` | 1. Eliminate **all 268 `deal_with_err` sites** and `zenon_common::errors::deal_with_err`, separating `ExecError::Revert(VmError)` from fatal `ExecError::Store(StoreError)`.<br>2. Port `AccountBlockVerifier` & `MomentumVerifier` onto `StateView`, `SporkIndex`, `U256`, and optional `PreverifiedMomentum` bit consultation (removing `zenon-wallet` from `zenon-vm`; preserving swapped chain-ID sentinels, PR #346, PR #350, height gates). | **`0` (`47 -> 47`)**: `deal_with_err` deleted; `#![deny(clippy::unwrap_used)]` enabled on `zenon-vm::verifier` (`47` root deps) | Verifier unit/oracle suites + layer-local **Bend Suite #6: `ledger` (`20` laws, `16` mutants)** |
| **Phase 5**<br>*Zero-Alloc VM, 12 Contracts & Genesis* | `L6b`–`L6.5`: `zenon-vm`, `zenon-genesis` | 1. Replace `AccountVmContextImpl` + `Supervisor` `7` `catch_unwind` blocks with typestate `UserVmCtx` / `EmbeddedVmCtx` / `PlasmaVmCtx` / `GenesisVmCtx` over `FlatOverlay`; delete `zenon-vm/src/bend_faults.rs`.<br>2. Refactor all 84 `EmbeddedMethod::validate_send_block` fns to take **immutable `&AccountBlock`** returning `CalldataCheck` (PR #339 parity with `0` clones/mutations).<br>3. Port all 12 embedded contracts to `U256`/`U512`/`I512` & fallible storage.<br>4. Make `zenon-genesis` zero-clone (`&Momentum`), drop `zenon-wallet` dep, & unify JSON loader. | **`-2` (`47 -> 45`: `-ripemd` `[common, vm]`, `-regex` `[abi, wallet, vm]`)** | `cargo test -p {zenon-vm,zenon-genesis}` + `vm_scenarios.json`, `genesis.json` + layer-local **Bend Suites #7 (`rewards`), #8 (`escrow`), #9 (`bridge_swap`: `22` laws, `15` mutants)** |
| **Phase 6**<br>*P2P Modernization & 4-Stage Sync Pipeline* | `L2` & `L7`: `zenon-p2p`, `zenon-protocol` | 1. Unify `ProtoRw` (delete `wstart`/`werr`), eliminate `BoxFuture`, migrate `NodeDb`/`PeerDb` to `AtomicSnapFile`, make `SwitcherServer` event-driven (stop legacy outside `p2p_mu`), and implement **Accepted `D2 = P2P-A`** (`~2,060`-LOC `Multistream 1.0 + Noise XX [RFC 8439 ChaCha20-Poly1305] + Yamux [256 KiB window flow control] + /znn/kad/1.0.0 [go-libp2p-kad-dht FIND_NODE interop] + /znn/eth/1`).<br>2. Delete `GoError`/`Sentinel` (`error.rs`); implement **4-Stage Sync Pipeline** (`Stage 1` `4x512` async fetch + dual token buckets + async `DeferSync` -> `Stage 2` `std::thread` `PreverifiedMomentum` + `UncommittedBodyError` -> `Stage 3` 8-thread MVCC prefetcher -> `Stage 4` intra-momentum chained `FlatOverlay` + `BatchCommitter` + `0..i` prefix commit) *(Stage 5)*. | **`-4` (`45 -> 41`: `-arc-swap`, `-socket2`, `-libp2p`, `-libp2p-stream` [sole user `zenon-p2p`], `-251` lockfile crates!)** + trim `tokio` to 5 features | `cargo test -p {zenon-p2p,zenon-protocol}` + `p2p.json` vectors + Yamux `256 KiB` window & `go-libp2p-kad-dht` `FIND_NODE` interop tests + layer-local **Bend Suite #10: `sync_reorg` (`18` laws, `12` mutants, `4` faults)** |
| **Phase 7**<br>*Pillar, Minimal HTTP/WS RPC, FFI & `MockNode`* | `L8`–`L9.5`: `zenon-pillar`, `zenon-node`, `zenon-app` *(Full 15-Crate Workspace Complete!)* | 1. Upgrade `PillarWorker` & zero-copy `Arc<AccountBlock>` K-way max-heap `ContentSelector` (`>` vs `<` tie-break, 5 budgets).<br>2. Share single `Arc<Supervisor>`; fix `ConsensusCache` cold-start bug; update `legacy_db::check_data_dir` for LevelDB + `fjall`.<br>3. Replace 7.1k-LOC `axum`/`tokio-tungstenite`/`reqwest` RPC stack with ~970-LOC minimal `tokio` HTTP/1.1 + RFC 6455 WS transport + lock-free `FrontierView` RPC dispatch (`5s` graceful stop drain before DB close) + ~120-LOC platform `osInfo`.<br>4. Enforce `libznn` no-`exit` FFI safety; replace `MockZenonImpl` log-scraping/double-exec with typed `ExecutionReceipt` `MockNode`. | **`-26` final evictions (`41 -> 15`)**: `bip39`, `rand`, `hex`, `base64`, `alloy-rlp`, `num-bigint`, `num-traits`, `num-integer`, `bytes`, `fjall` [`-66` lockfile], `tokio-util`, `futures`, `parking_lot`, `lru`, `axum`, `tokio-tungstenite`, `reqwest`, `thiserror`, `anyhow`, `tracing`, `tracing-subscriber`, `fs2`, `flate2`, `sysinfo`, `url`, `tempfile` -> **Final `15` direct workspace dependencies (`~56` external crates in `Cargo.lock`, `0` duplicates, `-88%`)!** | **Full `cargo test --locked --workspace`**, `protocol_mock_tests`, `chain_tests`, `verifier_context_test` + **Bend Suite #11: `selector_rpc` (`16` laws, `10` mutants, `3` faults)** |
| **Phase 8**<br>*Source-Overlay Faults, Docs Sync & 5-Gate Sign-Off* | `test/bend/`, `docs/`, `website/`, CI | 1. Upgrade `test/bend/node_faults.py` to transient source-overlay mutation (`48` faults across all 11 suites; `0` fault hooks in `crates/**`).<br>2. Update `PORTING.md` (fixing `embedded_tests.rs`/`e2e.rs` path drift), `OWNERSHIP.tsv` (`L0`–`L7` ranks), `AGENTS.md`, `docs/BEND_LAWS.md` (all 11 suites), `docs/MIXED_TESTNET_FUZZING.md`, and mirror into `website/docs/{architecture,verification,reference}/*` (`npm run typecheck && npm run build`).<br>3. Execute full **5-Gate Release Protocol** *(Stage 8)*. | Lockfile audited & frozen (`15` direct deps, `~56` external lockfile crates, `0` duplicates; `cargo audit` + `check_dag.py` enforced in `.github/workflows/test.yml`) | **All 5 Gates Green:** `300` Bend laws (`--verdict`), `195` mutants, `48` overlay faults, `SIGKILL` chaos, 3-way 6-node fuzzer, `6,000–10,000+ mom/s` Alphanet sync |

---

### Risk Register & Operational Mitigations

| Risk Area | Failure Mode if Mishandled | Concrete Mitigation Built Into This Plan |
|---|---|---|
| **On-Disk Format Upgrade (`v1 fjall -> v2 zenon-store`)** | Operator starts `znnd` v2 against an existing Go LevelDB or `zenon-rs` v1 `fjall` `--data` directory | `legacy_db::check_data_dir` runs at Step 1 of `Node::start()` before creating any files, detecting both LevelDB (`MANIFEST-*`/`*.ldb`) and `fjall` (`keyspaces/`/`version`) markers and exiting cleanly with instructions to sync a fresh `--data` dir (`< 20–30 min` at `6,000–10,000+ mom/s`). |
| **Subtle Numeric Overflow or `Div` vs `Quo` Drift** | Reward multiplication overflows 256 bits, or `dp::next_resource_price` uses `trunc_div` instead of `floor_div` | All intermediate reward/DP calculations type-check through `U512`/`I512` (which have **no** `std::ops::Div` trait impl, forcing explicit `.trunc_div()` vs `.floor_div()` at every call site!), verified by `pow_dp.json`, `vm_scenarios.json`, and Bend suites `arith_abi`, `plasma`, and `rewards`. |
| **Stage-2 Parallel Pre-Verify Error-Order Drift** | Rejecting a bad signature in Stage 2 masks an earlier `version`/`chain_id`/`MA` sentinel error or misattributes peer quarantine | Stage 2 **never rejects** — it writes `BlockPreverifyBits`, and Stage 4 evaluates contextual checks in exact `go-zenon` sequence before reading precomputed crypto bits (proven by Bend `sync_reorg::parallel_preverify_matches_serial` + 12th fuzz target `preverify_equiv`). |
| **Post-`Libp2pSpork` Yamux Flow Control & Kad Interop (`P2P-A`)** | Multi-megabyte RLP body stalls on Yamux `256 KiB` stream window or `FIND_NODE` protobuf/routing diverges against `go-libp2p-kad-dht` | Phase 6 dedicated Yamux `256 KiB` `WindowUpdate` stress tests + `go-libp2p-kad-dht` `FIND_NODE` interop suite + `noise_yamux` fuzz target + Gate 5 3-way 6-node `mixed-testnet-fuzzer` (`go-zenon` + `go-zenon-v1` + `zenon-rs` v2) across live `Libp2pSpork` cutover and rogue `/znn/eth/1` attacks (with `ModernBackend` keeping `P2P-B` strictly isolated as a contingency reference). |
| **Mid-Batch Unknown Spork or `SIGKILL` Power Loss** | 256-momentum `BatchCommitter` commits across an unimplemented spork height or loses momentums on `kill -9` | Per-height `spork_index.all_enforced_implemented(h)` check flushes `0..(h-1)` (`enforcement_height - 1`) and halts before `h`; dual-superblock `redb` CoW `fdatasync` + `HeightLog::reconcile_to(btree_frontier)` guarantees `0` lost committed momentums under Gate 4 `SIGKILL` chaos testing. |
