---
id: storage-and-wire
title: Storage & Wire Parity
sidebar_position: 2
---

# Storage & Wire Parity

Consensus compatibility with `go-zenon-v1` requires exact byte-level parity across state hashing, Protobuf, RLP, ABI, JSON, and cryptography. The v2 re-architecture changed how state is stored and executed, not what is hashed: key prefixes, value encodings, wire formats, and `ChangesHash` bytes are identical to `go-zenon-v1`.

## Pure-Rust Storage (`zenon-store`)

`crates/zenon-store` replaced both the v1 `fjall` LSM backend and the old `zenon-common::db` layer. Each part matches one access pattern:

| Component | What it stores | Notes |
|---|---|---|
| **`RedbEngine`** | One `redb` 5 copy-on-write B+tree at `<DataDir>/nom/state.db` with five tables: `NomState`, `NomMeta`, `ChainCache`, `ChainCacheRb`, `Consensus` | Every batch commits all tables in one transaction with `Durability::Immediate`, and bumps a monotonic `commit_tx_id` kept in `NomMeta` |
| **`HeightLog`** | Height-indexed history: forward patches (`0x66`), rollback patches (`0x77`), and serialized momentums (`0x02`) under `nom/history/` | Append-only CRC-32C segments with a fixed-stride `heights.idx`; on open it truncates any tail the B+tree never committed |
| **`WriteOnceStore`** | Write-once random-hash `NomState` prefixes under `nom/write_once/` | Immutable sorted runs with 14-bit-per-key Bloom filters. Small ones are merged by the commit, large ones by the thread `zenon-store-merger`. Merging begins above 12 runs at the latest, and a commit that would make more than 32 waits |
| **`AtomicSnapFile`** | P2P `nodeDB` / `peerDB` snapshots | SHA3-256-checked envelope written via temp file, `fsync`, and rename |
| **`FlatOverlay`** | In-memory per-block / per-momentum execution overlay | Lock-free single-owner overlay (replacing v1 `MemDb` / `MergedDb` decorators) that emits the exact `goleveldb.Batch.Dump()` patch used for `ChangesHash` |
| **`HotStateCache`** | Recently committed state | 256 shards, each tagged with the `commit_tx_id` it reflects; only the Stage-5 flusher applies commits and only a post-drain `pop()` applies rollbacks, and a reader hits only when its snapshot's `commit_tx_id` matches |
| **`VersionedStore`** | The commit pipeline | Double-buffered Stage-5 flusher thread: Stage 4 keeps executing while the previous batch is `fdatasync`ed |

- **Exact `PatchHash` / `ChangesHash` parity:** Every state transition encodes its KV mutation batch in the exact `goleveldb.Batch.Dump()` byte format before hashing, so `changesHash` values match on every momentum and account block. `ChangesHash` is computed from the in-memory overlay before anything reaches disk.
- **Exact KV key prefixes:** All logical key layouts are preserved, including little-endian epoch keys for `RewardDepositHistory` and `PillarEpochHistory`.
- **Legacy data directories:** v2 cannot read the stores of go-zenon-v1 (Pebble), go-zenon (LevelDB) or zenon-rs v1 (`fjall`). `legacy_db::check_data_dir` (in `zenon-node`) inspects `nom/`, `cache/`, `consensus/` and `network/` before any store file is created and refuses to start when it finds one of them without a v2 store.
- **Start:** a start takes about as long after a crash as after a normal stop. Every `redb` commit also stores which pages of `state.db` are in use, so nothing has to be repaired. The timestamps of all momentums come from `nom/history/timestamps.dat`; a page of it that is missing, damaged or of another branch is made again from the `HeightLog`.
- **Crash safety:** `crates/zenon-store/tests/sigkill_chaos.rs` kills writer processes with `SIGKILL` mid-commit and checks that the reopened store has no corrupt superblocks or `HeightLog` CRC errors and matches the committed state byte for byte.

## Stack-Safe Wire Decoders

Because `AccountBlock.descendant_blocks` is recursive and P2P wire frames can reach `10 MiB`, naive recursive deserializers could overflow fixed Rust thread stacks on malicious frames. All three codecs use heap-stacked iterative decoders, built on in-tree `zenon-common` primitives (no `prost` or `alloy-rlp`):

| Codec | Implementation | Protection |
|---|---|---|
| **Protobuf** | `zenon-nom/src/proto.rs` on `zenon_common::protowire` | Matches Go's `protowire.DefaultRecursionLimit` (`10,000`), enforces exact byte lengths (`Address=20`, `Hash=32`, `ZTS=10`, `Nonce=8`), preserves tag `17` (`difficulty`, tag `16` skipped) |
| **RLP** | `zenon-nom/src/rlp.rs` on `zenon_common::rlp` | Matches Go struct reflection (`AccountHeader` nested `[addr, [hash, height]]`, `Nonce` as `[[8 bytes]]`, optional v2 momentum prices, minimal unsigned `Amount`), canonical-length checks, `10,000` depth cap, `10 MiB` frame cap |
| **JSON** | Heap-stacked iterative parser (`zenon-nom/src/json.rs`) | Matches `MaxDescendantDepth = 10,000`, `MaxAmountDigits = 77` pre-parse guard, empty `data` normalization (`""`) |

## Cryptography & Numerics

- **Hash Separation:** Strictly separates **FIPS-202 SHA3-256** (block/momentum hashing, addresses, PoW, ABI 4-byte method selectors, `PatchHash`, HTLC SHA3) from **legacy Keccak-256** (DevP2P discovery and RLPx handshake, Bridge EVM message hashing).
- **Signatures & Curves:** Ed25519 (`ed25519-dalek`; `curve25519-dalek` point decompression with small-order rejection for PTLC), secp256k1 ECDSA via `k256` (Swap claims, DevP2P / P2P-A identity, Bridge TSS), and BIP-340 Schnorr (PTLC proxy unlock). RIPEMD-160, BLAKE2b, Argon2id, BIP-39, Bech32, and base64 are implemented in-tree.
- **Euclidean vs Truncated Division:** Fixed-width `Int<N>` keeps Go's `big.Int.Div` (`floor_div`) vs `big.Int.Quo` (`trunc_div`) distinction in Dynamic Plasma price step-downs and reward splits. `Uint<N>` / `Int<N>` (`U256`, `U512`, `U768`, `I256`, `I512`) and `WireInt` replaced `num-bigint`; proved bit widths are recorded in `docs/NUMERIC_BOUNDS.md`.
