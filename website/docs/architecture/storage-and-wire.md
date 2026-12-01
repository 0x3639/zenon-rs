---
id: storage-and-wire
title: Storage & Wire Parity
sidebar_position: 2
---

# Storage & Wire Parity

Consensus compatibility with `go-zenon` requires exact byte-level parity across state hashing, Protobuf, RLP, ABI, JSON, and cryptography.

## Pure-Rust Storage (`fjall` LSM)

`zenon-rs` replaces `goleveldb` with **`fjall` 3.x**, a pure-Rust `Send + Sync` LSM-tree storage engine:

- **Zero C/C++ build dependencies** — compiles cleanly across Linux, macOS, and Windows with standard Cargo toolchains.
- **Exact `PatchHash` / `ChangesHash` parity:** Every state transition encodes its KV mutation batch using the exact `goleveldb.Batch.Dump()` byte format before hashing, guaranteeing identical `changesHash` values on every momentum and account block.
- **Exact KV key prefixes:** Preserves all legacy key layouts, including little-endian keys for `RewardDepositHistory` and `PillarEpochHistory`.
- **Single-lookup `MergedDb` fast path:** `MergedDb` overlays in-memory patches atop `fjall` without redundant double-lookups, paired with tuned block-cache/filter pinning and buffered log writes (`64eb6a7`).

## Stack-Safe Wire Decoders

Because `AccountBlock.descendant_blocks` is recursive and P2P wire frames can reach `10 MiB`, naive recursive deserializers could overflow fixed Rust thread stacks on malicious frames. `zenon-nom` eliminates this risk across all three codecs:

| Codec | Implementation | Protection |
|---|---|---|
| **Protobuf** | Heap-stacked iterative decoder (`zenon-nom/src/proto.rs`) | Matches Go's `protowire.DefaultRecursionLimit` (`10,000`), enforces exact byte lengths (`Address=20`, `Hash=32`, `ZTS=10`, `Nonce=8`), preserves tag `17` (`difficulty`, tag `16` skipped) |
| **RLP** | Explicit `alloy_rlp` encoders/decoders (`zenon-nom/src/rlp.rs`) | Matches Go struct reflection (`AccountHeader` nested `[addr, [hash, height]]`, `Nonce` as `[[8 bytes]]`, optional v2 momentum prices, minimal unsigned `Amount`), iterative depth guard |
| **JSON** | Heap-stacked iterative parser (`zenon-nom/src/json.rs`) | Matches `MaxDescendantDepth = 10,000`, `MaxAmountDigits = 77` pre-parse guard, empty `data` normalization (`""`) |

## Cryptography & Numerics

- **Hash Separation:** Strictly separates **FIPS-202 SHA3-256** (block/momentum/tx hashing, PoW, HTLC SHA3) from **legacy Keccak-256** (ABI 4-byte function selectors).
- **Signatures & Curves:** Ed25519 (`ed25519-dalek` + `curve25519-dalek` strict canonical point checks for PTLC), secp256k1 ECDSA (Swap claims, DevP2P/libp2p identity, Bridge TSS), and BIP-340 Schnorr (PTLC proxy unlock).
- **Euclidean vs Truncated Division:** Preserves Go's `big.Int.Div` (`num_integer::Integer::div_floor`) vs `big.Int.Quo` (`/`) distinction in Dynamic Plasma price step-downs and reward splits.
