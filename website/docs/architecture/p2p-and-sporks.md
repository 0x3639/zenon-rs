---
id: p2p-and-sporks
title: P2P Networking & Sporks
sidebar_position: 4
---

# P2P Networking & Sporks

## Dual-Stack P2P Architecture

`zenon-p2p` implements both Zenon P2P stacks and the live transport switcher required to cross `Libp2pSpork` seamlessly without restarting:

| Transport | Protocol / Framing | Discovery | Status |
|---|---|---|---|
| **Legacy DevP2P** | RLPx encrypted TCP framing (`zenon-p2p::legacy`) | UDP v4 Kademlia (`enode://` seeders) | Active pre-`Libp2pSpork` |
| **libp2p** | Noise + Yamux + raw stream **`/znn/eth/1`** (`[be_u32(code) \|\| be_u32(len) \|\| RLP]`) | Kademlia DHT **`/znn/kad/1.0.0`**, Identify, Ping, AutoNAT, UPnP | Active post-`Libp2pSpork` (or immediately when `"P2PBackend": "libp2p"`) |

### Peer Quarantine & Validation Classification

When a remote peer delivers an invalid momentum or account block during sync or gossip, `zenon-protocol::chain_bridge` maps `VerifierError` validation failures (including invalid Ed25519 public key lengths via `VerifierError::MSignatureInvalid`, PR `#3`) to `ErrDataInvalid`, recording the hash in `rejectedCandidates` and quarantining misbehaving peers.

## Implemented Sporks (8 / 8)

All eight implemented protocol sporks match `go-zenon/dev` activation heights, delay windows, and consensus rules identically:

| # | Spork | Key Protocol Behavior |
|---:|---|---|
| 1 | `AcceleratorSpork` | Enables Accelerator-Z project creation, Pillar voting, phase funding, and donations |
| 2 | `HtlcSpork` | Enables SHA3-256 and SHA-256 Hash Time-Locked Contracts + proxy unlock controls |
| 3 | `BridgeAndLiquiditySpork` | Enables Bridge & Liquidity embedded contracts, TSS key rotation, and LP staking rewards |
| 4 | `Libp2pSpork` | Triggers live P2P switchover from legacy DevP2P/RLPx to libp2p (`/znn/eth/1`) |
| 5 | `DynamicPlasmaSpork` | Transitions momentums `v1 → v2` with Euclidean `nextFusionPrice`/`nextWorkPrice`, enforces ack-recency (S-7), forbids `UserReceive` data (PR `#179`), caps multi-epoch settlement loops, activates PR `#339`/`#346` |
| 6 | `PTLCSpork` | Enables Point Time-Locked Contracts (Ed25519, BIP-340 Schnorr proxy unlock, secp256k1 scalar, reclaim locks) |
| 7 | `EmbeddedRefundSpork` | Refunds user funds automatically when an embedded contract call fails validation on receive |
| 8 | `EpochRewardTermsSpork` | Protects Pillar delegation reward-split changes across epoch boundaries (`UpdatePillar`, PR `#288`) |

### Emergency Unknown-Spork Halt

If `SporkAddress` activates a spork ID not implemented in the binary, `add_momentum_transaction` rolls back momentum `enforcementHeight` before committing (leaving the canonical frontier at `enforcementHeight - 1`), halting momentum progression identically across `go-zenon` and `zenon-rs` until operators upgrade.
