# zenon-rs

A pure-Rust full-node and Pillar validator implementation of the **Zenon Network of Momentum (NoM)**, ported 1:1 behaviorally from [`zenon-network/go-zenon`](https://github.com/zenon-network/go-zenon) (`dev`, commit `175f30560fa7347880f0c98cabb1ad27ba849f06`).

> **Experimental Status:** `zenon-rs` is under active testing and hardening. While it has synced live Zenon mainnet end-to-end and passed mixed-validator differential fuzzing against `go-zenon`, exercise caution before running production Pillar keys without independent review and backups.

---

## Highlights

- **1:1 Protocol & Wire Parity with `go-zenon`**
  - Identical Protobuf, RLP, ABI, JSON-RPC, WebSocket subscription, wallet keyfile, PoW, Dynamic Plasma, and `PatchHash` / `ChangesHash` (`goleveldb.Batch.Dump()`) encodings.
  - Full dual-transport P2P stack supporting both legacy DevP2P/RLPx and libp2p (`/znn/eth/1`, `/znn/kad/1.0.0`) with live `Libp2pSpork` cutover.
  - All **12 embedded contracts** (`Plasma`, `Pillar`, `Token`, `Sentinel`, `Swap`, `Stake`, `Accelerator`, `Spork`, `HTLC`, `PTLC`, `Bridge`, `Liquidity`) and all **8 implemented sporks** (including `DynamicPlasmaSpork`, `PTLCSpork`, `EmbeddedRefundSpork`, `EpochRewardTermsSpork`, and upstream PRs #339, #344, #346, #347).
- **Pure-Rust Storage (`fjall` LSM)**
  - No C/C++ FFI storage dependencies; `Send + Sync` transactional LSM storage with deterministic patch hashing and WAL crash recovery.
- **Memory-Safe Concurrency**
  - Zero `unsafe` code across all protocol, consensus, VM, storage, P2P, RPC, and CLI crates (the only `unsafe` block in the workspace is the `extern "C"` boundary in `zenon_app::libznn`).
  - Documented lock hierarchy ([`OWNERSHIP.tsv`](OWNERSHIP.tsv)) and per-instance `Arc<ProtocolParams>` without mutable process globals.
- **Differential & Formal Verification**
  - **Live Mainnet Sync:** Synced Zenon mainnet from genesis to tip (`14.76M+` momentums), with `10.83M+` momentums verified hash-for-hash against `go-zenon` (`0` mismatches).
  - **Golden-Vector Conformance:** 13 deterministic JSON vector suites in [`testdata/vectors/`](testdata/vectors/) generated directly from `go-zenon/dev` via [`tools/go-oracle/`](tools/go-oracle/).
  - **Formal Proofs (`Bend 2.0.40` + `Lean 4.34.0`):** 160 machine-checked protocol laws across `ledger`, `escrow`, `plasma`, and `rewards`, 101 witnessed mutants (100% caught), 21 fault-injection hooks, and exhaustive short-sequence equivalence ([`docs/BEND_LAWS.md`](docs/BEND_LAWS.md)).

---

## Workspace Architecture

All 56 Go packages from `go-zenon/dev` map deterministically into a strictly acyclic **14-crate Cargo workspace** (detailed in [`PORTING.md`](PORTING.md)):

```text
Layer 0:  zenon-common
Layer 1:  zenon-abi       zenon-nom       zenon-wallet    zenon-p2p
Layer 2:  zenon-pow       (common, wallet, nom, abi)
Layer 3:  zenon-chain     (common, nom, abi, pow)
Layer 4:  zenon-consensus (common, nom, abi, chain)
Layer 5:  zenon-vm        (common, wallet, nom, abi, pow, chain, consensus)
Layer 6:  zenon-genesis   (common, wallet, nom, abi, chain, vm)
          zenon-protocol  (common, nom, abi, chain, consensus, vm, p2p)
Layer 7:  zenon-pillar    (common, wallet, nom, abi, pow, chain, consensus, vm, protocol)
Layer 8:  zenon-node      (Layers 0..7)
Layer 9:  zenon-app       (common, wallet, genesis, p2p, node; bins + cdylib)
```

| Layer | Crate | Responsibility |
|---:|---|---|
| 0 | [`zenon-common`](crates/zenon-common) | Core types (`Address`, `Hash`, `HashHeight`, `ZTS`), FIPS-202 SHA3-256 / Keccak-256 / Ed25519 / secp256k1 crypto, `fjall` LSM KV layer, protocol params |
| 1 | [`zenon-abi`](crates/zenon-abi) | Embedded contract constants, ABI encoder/decoder, embedded contract schemas |
| 1 | [`zenon-nom`](crates/zenon-nom) | `AccountBlock`, `Momentum`, `DetailedMomentum`, stack-safe iterative Protobuf/RLP/JSON codecs |
| 1 | [`zenon-wallet`](crates/zenon-wallet) | BIP-39 mnemonics, Ed25519 derivation, Argon2id + AES-256-GCM keyfiles, keystore manager |
| 1 | [`zenon-p2p`](crates/zenon-p2p) | Legacy DevP2P/RLPx + discovery, libp2p (`/znn/eth/1`, `/znn/kad/1.0.0`), live spork transport switcher |
| 2 | [`zenon-pow`](crates/zenon-pow) | PoW target/nonce verification and Dynamic Plasma resource pricing |
| 3 | [`zenon-chain`](crates/zenon-chain) | Account & momentum stores, mailbox sequencer, account/momentum pools, acknowledgment recency, chain cache |
| 4 | [`zenon-consensus`](crates/zenon-consensus) | Pillar election algorithm, consensus points, epoch weight & delegation tracking |
| 5 | [`zenon-vm`](crates/zenon-vm) | Block/momentum verifiers, VM execution context, supervisor, all 12 embedded contracts |
| 6 | [`zenon-genesis`](crates/zenon-genesis) | Mainnet embedded genesis, custom `genesis.json` loader, deterministic mock genesis |
| 6 | [`zenon-protocol`](crates/zenon-protocol) | P2P handler, downloader, fetcher, broadcaster, peer quarantine, chain bridge |
| 7 | [`zenon-pillar`](crates/zenon-pillar) | Pillar producer worker, momentum content selector, schedule updater |
| 8 | [`zenon-node`](crates/zenon-node) | Node orchestration, HTTP & WebSocket JSON-RPC servers, all RPC APIs, cross-layer integration tests |
| 9 | [`zenon-app`](crates/zenon-app) | `znnd`, `devnet-keygen`, `genesishash` binaries and `libznn` C-FFI shared library (`cdylib`) |

---

## Quick Start

### Prerequisites

- **Rust toolchain `>= 1.90`** (`rustup`, `cargo`, `clippy`, `rustfmt`)

### Build from Source

```sh
git clone https://github.com/0x3639/zenon-rs.git
cd zenon-rs
cargo build --release --locked
```

Built artifacts are placed in `target/release/`:

| Artifact | Description |
|---|---|
| `target/release/znnd` | Zenon full node and Pillar validator daemon |
| `target/release/devnet-keygen` | Deterministic devnet keyfile and Pillar key generator |
| `target/release/genesishash` | Utility to compute the genesis momentum hash for a `genesis.json` |
| `target/release/libzenon_app.{dylib,so,dll}` | C-FFI shared library (`libznn` parity) |

### Run a Mainnet Full Node

```sh
./target/release/znnd
```

By default, `znnd` uses the same platform data directories and ports as `go-zenon`:

| Setting | Default |
|---|---|
| Data directory (Linux / Unix) | `$HOME/.znn` |
| Data directory (macOS) | `$HOME/Library/znn` |
| Data directory (Windows) | `%APPDATA%\znn` (or `%LOCALAPPDATA%\znn`) |
| P2P listen address | `0.0.0.0:35995` |
| HTTP JSON-RPC | `127.0.0.1:35997` |
| WebSocket JSON-RPC | `127.0.0.1:35998` |

> **Note on storage format:** `zenon-rs` stores chain state in a pure-Rust `fjall` database rather than `goleveldb`. Do not point `znnd` at an existing `go-zenon` data directory; use a fresh `--data` path (e.g., `./target/release/znnd --data ~/.znn-rs`).

### Configuration (`config.json`)

`znnd` reads `DataPath/config.json` (or `--config <path>`) using the same JSON schema as `go-zenon`. Example configuration for a Pillar validator or custom node:

```json
{
  "DataPath": "/path/to/znn-rs-data",
  "Name": "my-zenon-rs-node",
  "LogLevel": "info",
  "Producer": {
    "Address": "z1...",
    "Index": 0,
    "KeyFilePath": "producer-keyfile",
    "Password": "your-keyfile-password"
  },
  "RPC": {
    "EnableHTTP": true,
    "EnableWS": true,
    "HTTPHost": "127.0.0.1",
    "HTTPPort": 35997,
    "WSHost": "127.0.0.1",
    "WSPort": 35998,
    "HTTPVirtualHosts": ["localhost"]
  },
  "Net": {
    "ListenHost": "0.0.0.0",
    "ListenPort": 35995,
    "P2PBackend": "",
    "MinPeers": 8,
    "MinConnectedPeers": 16,
    "MaxPeers": 60
  }
}
```

- Omit `"Producer"` (or set it to `null`) to run a non-producing full node.
- Set `"P2PBackend": "libp2p"` when cold-syncing a network that has already activated `Libp2pSpork` and no longer accepts legacy DevP2P peers.

### CLI Flags & Subcommands

```sh
znnd [FLAGS] [SUBCOMMAND]
```

Subcommands: `version`, `license`, `help`.

Common flags:

| Flag | Description |
|---|---|
| `--config <FILE>` | Path to `config.json` (default: `DataPath/config.json`) |
| `--data <DIR>` | Main Zenon data directory |
| `--wallet <DIR>` | Wallet keyfiles directory (default: `DataPath/wallet`) |
| `--genesis <FILE>` | Override embedded mainnet genesis with a custom `genesis.json` |
| `--name <NAME>` | Node identity advertised on the network |
| `--host <ADDR>` / `--port <PORT>` | P2P listen host and port (default: `0.0.0.0:35995`) |
| `--max-peers <N>` | Maximum P2P peers (`0` disables networking) |
| `--http`, `--http-addr`, `--http-port` | Enable and bind HTTP JSON-RPC |
| `--ws`, `--ws-addr`, `--ws-port` | Enable and bind WebSocket JSON-RPC |
| `--loglevel <LVL>` | Log verbosity (`error`, `warn`, `info`, `debug`, `trace`) |

---

## JSON-RPC & WebSocket API

`znnd` exposes the full `go-zenon` JSON-RPC 2.0 API over HTTP (`35997`) and WebSocket (`35998`):

```sh
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}'
```

Supported namespaces:

- `ledger.*` — momentums, account blocks, account info, unreceived/unconfirmed blocks, publish transactions, and WebSocket `ledger.subscribe` streams (`momentums`, `allAccountBlocks`, `accountBlocksByAddress`, `unreceivedAccountBlocksByAddress`).
- `stats.*` — `syncInfo`, `networkInfo`, `osInfo`, `processInfo`, `runtimeInfo`, `extraData`.
- `embedded.*` — `plasma`, `pillar`, `token`, `sentinel`, `swap`, `stake`, `accelerator`, `spork`, `htlc`, `ptlc`, `bridge`, and `liquidity`.

---

## Testing & Verification

### Workspace Build, Lint & Test Suite

```sh
cargo check --workspace --all-targets
cargo check --package zenon-node --features bend-faults --all-targets
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

### Golden-Vector Differential Parity

Deterministic vectors generated from the real `go-zenon/dev` oracle live in [`testdata/vectors/`](testdata/vectors/) (`abi.json`, `chain.json`, `consensus.json`, `crypto_types.json`, `genesis.json`, `nom.json`, `p2p.json`, `patch_db.json`, `pow_dp.json`, `rlp.json`, `vm_scenarios.json`, `wallet.json`, and `bend_plasma_rewards_traces.json`) and are verified automatically during `cargo test --workspace`.

### Formal Verification (`Bend 2.0.40` + `Lean 4.34.0`)

`test/bend/` verifies 160 machine-checked laws across four protocol suites (`ledger`, `escrow`, `plasma`, `rewards`), 101 witnessed mutants, 21 Rust fault-injection hooks (strictly gated behind `--features bend-faults`), and exhaustive trace equivalence against the Rust node:

```sh
# Formal proofs, Lean 4.34.0 kernel verdict, and all 101 witnessed mutants:
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step pipeline (proofs + Lean verdict + mutants + node differential + fault injection + exhaustive):
test/bend/run.sh
```

See [`docs/BEND_LAWS.md`](docs/BEND_LAWS.md) for prerequisites, environment variables, and per-law documentation.

---

## Documentation

- [`PORTING.md`](PORTING.md) — Complete Go-to-Rust crate mapping, wire/Protobuf/RLP/ABI/storage/numeric parity rules, and spork specifications.
- [`OWNERSHIP.tsv`](OWNERSHIP.tsv) — Concurrency architecture, async lock rules, startup/shutdown ordering, and lock hierarchy.
- [`docs/BEND_LAWS.md`](docs/BEND_LAWS.md) — Formal Bend 2.0.40 models, 160 laws, Lean kernel verification, mutants, and fault hooks.
- [`AGENTS.md`](AGENTS.md) — Engineering and verification standards for contributors.

---

## License

Workspace manifests declare `MIT` (`Cargo.toml`); `zenon-rs` is a behavioral port of [`zenon-network/go-zenon`](https://github.com/zenon-network/go-zenon) (GPL-3.0, reflected in `znnd license`).
