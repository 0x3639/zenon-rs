---
id: p2p-and-sporks
title: P2P Networking & Sporks
sidebar_position: 4
---

# P2P Networking & Sporks

## Dual-Stack P2P Architecture

`zenon-p2p` implements both Zenon P2P stacks and the live transport switcher (`SwitcherServer`) required to cross `Libp2pSpork` without restarting:

| Transport | Protocol / Framing | Discovery | Status |
|---|---|---|---|
| **Legacy DevP2P** | RLPx encrypted TCP framing (`zenon_p2p::legacy`) | UDP v4 Kademlia (`enode://` seeders) | Active pre-`Libp2pSpork` |
| **P2P-A** (in-tree libp2p protocols, `zenon_p2p::modern`) | TCP + `/multistream/1.0.0` + Noise XX + `/yamux/1.0.0`, raw stream **`/znn/eth/1`** (`[be_u32(code) \|\| be_u32(len) \|\| RLP]`) | Kademlia **`/znn/kad/1.0.0`** (`FIND_NODE`), Identify (`/ipfs/id/1.0.0`), Ping (`/ipfs/ping/1.0.0`), UPnP / NAT-PMP port mapping | Active post-`Libp2pSpork` (or immediately when `"P2PBackend": "libp2p"`) |

### P2P-A (Post-`Libp2pSpork` Backend)

When `Libp2pSpork` activates, `SwitcherServer` stops the legacy server and starts `modern::backend::ModernBackend` (the port of Go's `p2p/libp2p` server, peer, stream, `peerDB`, bootstrap and identity logic) on top of `modern::ModernServer`. It is the only post-spork backend; the `rust-libp2p` crates (`libp2p`, `libp2p-stream`) were removed from the workspace in Phase 8.

- **Noise XX** (`Noise_XX_25519_ChaChaPoly_SHA256`) accepts both secp256k1 and Ed25519 remote peer identities and derives canonical libp2p PeerIds.
- **ChaCha20-Poly1305** is implemented in-tree and checked against RFC 8439 and a vendored 325-case Wycheproof file (`testdata/vectors/wycheproof_chacha20_poly1305.json`).
- **Yamux** uses `256 KiB` initial stream windows with `WindowUpdate` flow control. We open at most `256` streams in a session; those that a remote opens have go-libp2p's limits for each peer and protocol.
- **Kademlia** uses the Zenon protocol ID `/znn/kad/1.0.0` with iterative `FIND_NODE` lookups that ask 10 peers at once (`alpha`), end when the closest 3 (`beta`) have answered, and last 10 s at most, like those of go-libp2p-kad-dht.
- **Interop:** before `rust-libp2p` was removed, P2P-A was signed off live against `rust-libp2p` and against `go-zenon` running real `go-libp2p` (secp256k1 and Ed25519 identities, both dial directions). The go-libp2p wire is now pinned by the `libp2p_wire` golden vectors in `testdata/vectors/p2p.json`.

### Peer Quarantine & Validation Classification

A peer that serves an invalid momentum when it is asked for it, after an announcement or in a sync, is disconnected and quarantined for an hour. The hash of the momentum is remembered for an hour as well, but only if the hash alone decides that it is invalid: a wrong signature, for example, says nothing about the momentum that the hash belongs to.

Two cases are held against nobody:

- **A momentum that a peer passed on without being asked.** `go-zenon` up to v0.0.10 forwards a momentum before it looks at more than the parent, so the sender is usually an honest relay. The message only shows that the peer holds the parent. If the node does not import the momentum, it may ask the peer for its chain once it has caught up with that parent, and takes an empty answer for "I don't have it either".
- **A momentum that is ahead of the local clock**, if the producer elected for its slot signed it. Its time may be right moments later, and the node then checks it like any other.

Because nobody answers for a relayed momentum, its hash, signature, list of account blocks and producer are checked before the blocks themselves are verified or executed, and at most 16 of a peer wait in the queue.

## Implemented Sporks (8 / 8)

All eight implemented protocol sporks match `go-zenon-v1` activation heights, delay windows, and consensus rules identically:

| # | Spork | Key Protocol Behavior |
|---:|---|---|
| 1 | `AcceleratorSpork` | Enables Accelerator-Z project creation, Pillar voting, phase funding, and donations |
| 2 | `HtlcSpork` | Enables SHA3-256 and SHA-256 Hash Time-Locked Contracts + proxy unlock controls |
| 3 | `BridgeAndLiquiditySpork` | Enables Bridge & Liquidity embedded contracts, TSS key rotation, and LP staking rewards |
| 4 | `Libp2pSpork` | Triggers live P2P switchover from legacy DevP2P/RLPx to P2P-A (`/znn/eth/1`, `/znn/kad/1.0.0`) |
| 5 | `DynamicPlasmaSpork` | Transitions momentums `v1 → v2` with Euclidean `nextFusionPrice`/`nextWorkPrice`, enforces ack-recency (S-7), forbids `UserReceive` data (PR `#179`), caps multi-epoch settlement loops, activates PR `#339`/`#346` |
| 6 | `PTLCSpork` | Enables Point Time-Locked Contracts (Ed25519, BIP-340 Schnorr proxy unlock, secp256k1 scalar, reclaim locks) |
| 7 | `EmbeddedRefundSpork` | Refunds user funds automatically when an embedded contract call fails validation on receive |
| 8 | `EpochRewardTermsSpork` | Protects Pillar delegation reward-split changes across epoch boundaries (`UpdatePillar`, PR `#288`) |

### Emergency Unknown-Spork Halt

If `SporkAddress` activates a spork ID not implemented in the binary, `add_momentum_transaction` rolls back momentum `enforcementHeight` before committing (leaving the canonical frontier at `enforcementHeight - 1`), halting momentum progression identically across `go-zenon-v1` and `zenon-rs` until operators upgrade.
