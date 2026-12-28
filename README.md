# zenon-rs

A pure-Rust full-node and Pillar validator implementation of the **Zenon Network of Momentum (NoM)**, first ported from [`zenon-network/go-zenon`](https://github.com/zenon-network/go-zenon). Its behaviour reference is now [`0x3639/go-zenon-v1`](https://github.com/0x3639/go-zenon-v1) `dev`: the goal is byte-for-byte parity in wire, logical storage keys, consensus and JSON-RPC. That work is in progress on `dev`; where this page says `go-zenon`, it describes behaviour inherited from the first port, which changes wherever `go-zenon-v1` differs.

> **Experimental Status:** `zenon-rs` is under active testing and hardening. The v1 port synced live Zenon mainnet end-to-end and passed mixed-validator differential fuzzing against `go-zenon`; the v2 re-architecture (Phases 0–8 of [`docs/ARCHITECTURE_UPGRADE_PLAN.md`](docs/ARCHITECTURE_UPGRADE_PLAN.md)) keeps every consensus, wire and storage-key rule byte-for-byte. Exercise caution before running production Pillar keys without independent review and backups.

---

## Highlights

- **Protocol & Wire Parity** (target: `go-zenon-v1` `dev`)
  - Identical Protobuf, RLP, ABI, JSON-RPC, WebSocket subscription, wallet keyfile, PoW, Dynamic Plasma, and `PatchHash` / `ChangesHash` (`goleveldb.Batch.Dump()`) encodings.
  - Dual-stack P2P: legacy DevP2P/RLPx before `Libp2pSpork`, then the in-tree **P2P-A** libp2p-protocol stack (`/multistream/1.0.0`, Noise XX, Yamux, Identify, Ping, `/znn/kad/1.0.0` Kademlia, `/znn/eth/1`) with a live `SwitcherServer` cutover. `rust-libp2p` was evicted in Phase 8 after a live 3-way interop sign-off (P2P-A <-> `rust-libp2p` <-> `go-zenon`/`go-libp2p`).
  - All **12 embedded contracts** (`Plasma`, `Pillar`, `Token`, `Sentinel`, `Swap`, `Stake`, `Accelerator`, `Spork`, `HTLC`, `PTLC`, `Bridge`, `Liquidity`) and all **8 implemented sporks** (including `DynamicPlasmaSpork`, `PTLCSpork`, `EmbeddedRefundSpork`, `EpochRewardTermsSpork`, and upstream PRs #339, #344, #346, #347).
- **Pure-Rust Storage (`zenon-store`)**
  - One `redb` 5 copy-on-write B+tree (`<DataDir>/nom/state.db`, tables `NomState`, `NomMeta`, `ChainCache`, `ChainCacheRb`, `Consensus`) committed atomically with an append-only `HeightLog` for per-height patches and momentums, a `WriteOnceStore` for write-once hash indexes, a 256-shard `HotStateCache` keyed by a monotonic `commit_tx_id`, and a double-buffered Stage-5 flusher (`VersionedStore`). VM execution runs on an in-memory `FlatOverlay` that produces the exact `ChangesHash` patch. No C/C++ FFI.
- **Small, Audited Dependency Surface**
  - 15 direct external crates (`sha3`, `sha2`, `hmac`, `ed25519-dalek`, `curve25519-dalek`, `k256`, `aes-gcm`, `aes`, `ctr`, `getrandom`, `zeroize`, `serde`, `serde_json`, `redb`, `tokio`), down from 53 in v1. `Cargo.lock` holds 73 external packages with 0 duplicate versions (459 entries with 33 duplicated names at Commit 0, -84%); `scripts/check_dag.py --phase 8` enforces these budgets and full 40-character SHA pins for every GitHub Action.
  - Protobuf, RLP, Bech32, base64, RIPEMD-160, BLAKE2b, Argon2id, BIP-39, ChaCha20-Poly1305, fixed-width `Uint<N>`/`Int<N>` arithmetic, and the HTTP/1.1 + WebSocket RPC transport are implemented in-tree.
- **Memory-Safe Concurrency**
  - 15 of the 16 workspace crates `#![forbid(unsafe_code)]`; `zenon-app` denies it and allows it only in the `libznn` `extern "C"` module, and the `znnd`, `devnet-keygen`, `plasma-setvars` and `genesishash` binaries forbid it.
  - Strict `L0`–`L7` lock ranks asserted in debug builds by `zenon_common::sync` ([`OWNERSHIP.tsv`](OWNERSHIP.tsv)) and per-instance `Arc<ProtocolParams>` without mutable process globals.
- **Differential & Formal Verification**
  - **Live Mainnet Sync (v1):** The v1 port synced Zenon mainnet from genesis to tip (`14.76M+` momentums), with `10.83M+` momentums verified hash-for-hash against `go-zenon` (`0` mismatches).
  - **v2 Replay Parity:** The Phase 5 headless replay matched `go-zenon` on every `Momentum.Hash` and `Momentum.ChangesHash` across `30,999` recorded momentums (`0` / `0` diffs, [`docs/BASELINE_MANIFEST.md`](docs/BASELINE_MANIFEST.md) §7).
  - **Golden-Vector Conformance:** 13 deterministic JSON vector suites in [`testdata/vectors/`](testdata/vectors/) generated directly from `go-zenon/dev` via [`tools/go-oracle/`](tools/go-oracle/), plus a vendored 325-case Wycheproof ChaCha20-Poly1305 suite.
  - **Formal Proofs (`Bend 2.0.40` + `Lean 4.34.0`):** 303 machine-checked protocol laws across 11 suites, 236 witnessed mutants (all caught), 48 transient source-overlay node faults, and exhaustive short-sequence equivalence ([`docs/BEND_LAWS.md`](docs/BEND_LAWS.md)).

---

## Workspace Architecture

All 56 Go packages from `go-zenon/dev` map deterministically into a strictly acyclic **16-crate Cargo workspace**: 15 production crates plus the dev-only `zenon-testkit` (detailed in [`PORTING.md`](PORTING.md)). `scripts/check_dag.py` enforces `rank(dependency) < rank(crate)` for normal and dev dependencies:

```text
Layer -1:  zenon-testkit   (dev-only; zero dependencies)
Layer 0:   zenon-common
Layer 1:   zenon-abi       (common)
           zenon-store     (common)
Layer 2:   zenon-nom       (common, store)
           zenon-wallet    (common)
           zenon-p2p       (common, store)
Layer 3:   zenon-pow       (common, nom, abi)
Layer 4:   zenon-chain     (common, abi, nom, pow, store)
Layer 5:   zenon-consensus (common, abi, nom, chain, store)
Layer 6:   zenon-vm        (common, abi, nom, pow, chain, consensus, store)
Layer 6.5: zenon-genesis   (common, abi, nom, chain, store, vm; dev: consensus)
Layer 7:   zenon-protocol  (common, abi, nom, pow, chain, consensus, vm, p2p, store; dev: genesis)
Layer 8:   zenon-pillar    (common, wallet, abi, nom, pow, chain, consensus, vm, protocol, store)
Layer 9:   zenon-node      (all of Layers 0..8)
Layer 9.5: zenon-app       (common, wallet, abi, nom, pow, genesis, p2p, node; bins + cdylib)
```

| Layer | Crate | Responsibility |
|---:|---|---|
| -1 | [`zenon-testkit`](crates/zenon-testkit) | Dev-only tape-based shrinking property-test harness (zero dependencies) |
| 0 | [`zenon-common`](crates/zenon-common) | Core types (`Address`, `Hash`, `HashHeight`, `ZTS`), FIPS-202 SHA3-256 / Keccak-256 / Ed25519 / secp256k1 crypto, `Uint<N>`/`Int<N>`/`WireInt` numerics, `protowire` and RLP codecs, ranked sync primitives, KV traits, protocol params |
| 1 | [`zenon-abi`](crates/zenon-abi) | Embedded contract constants, ABI encoder/decoder, embedded contract schemas |
| 1 | [`zenon-store`](crates/zenon-store) | `redb` state engine, `HeightLog`, `WriteOnceStore`, `AtomicSnapFile`, `FlatOverlay`, `HotStateCache`, `VersionedStore` Stage-5 flusher, `Patch` (`Batch.Dump()`) |
| 2 | [`zenon-nom`](crates/zenon-nom) | `AccountBlock`, `Momentum`, `DetailedMomentum`, stack-safe iterative Protobuf/RLP/JSON codecs |
| 2 | [`zenon-wallet`](crates/zenon-wallet) | BIP-39 mnemonics, SLIP-0010 Ed25519 derivation, Argon2id + AES-256-GCM keyfiles, keystore manager |
| 2 | [`zenon-p2p`](crates/zenon-p2p) | Legacy DevP2P/RLPx + discovery, P2P-A (`/znn/eth/1`, `/znn/kad/1.0.0`), spork-gated `SwitcherServer` |
| 3 | [`zenon-pow`](crates/zenon-pow) | PoW target/nonce verification and Dynamic Plasma resource pricing |
| 4 | [`zenon-chain`](crates/zenon-chain) | Account & momentum stores, mailbox sequencer, account/momentum pools, acknowledgment recency, chain cache, spork/time/delegation indexes |
| 5 | [`zenon-consensus`](crates/zenon-consensus) | Pillar election algorithm, consensus points, epoch weight & delegation tracking |
| 6 | [`zenon-vm`](crates/zenon-vm) | Block/momentum verifiers, VM execution context, supervisor, all 12 embedded contracts |
| 6.5 | [`zenon-genesis`](crates/zenon-genesis) | Mainnet embedded genesis, custom `genesis.json` loader, deterministic mock genesis |
| 7 | [`zenon-protocol`](crates/zenon-protocol) | P2P handler, downloader, fetcher, broadcaster, peer quarantine, chain bridge, sync pipeline stages |
| 8 | [`zenon-pillar`](crates/zenon-pillar) | Pillar producer worker, momentum content selector, schedule updater |
| 9 | [`zenon-node`](crates/zenon-node) | Node orchestration, pure-Tokio HTTP/1.1 + WebSocket JSON-RPC transport and server, all RPC APIs, cross-layer integration tests |
| 9.5 | [`zenon-app`](crates/zenon-app) | `znnd`, `devnet-keygen`, `plasma-setvars`, `genesishash` binaries and `libznn` C-FFI shared library (`cdylib`) |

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
| `target/release/devnet-keygen` | Makes the devnet of `go-zenon-v1`: wallet, genesis and the configuration of six nodes |
| `target/release/plasma-setvars` | Shows or sets the Dynamic Plasma variables of a chain through the RPC of a node |
| `target/release/genesishash` | Utility to compute the genesis momentum hash for a `genesis.json` |
| `target/release/libzenon_app.{dylib,so,dll}` | C-FFI shared library (`libznn` parity) |

### Run a Mainnet Full Node

```sh
./target/release/znnd
```

By default, `znnd` uses these platform data directories and ports:

| Setting | Default |
|---|---|
| Data directory (Linux / Unix) | `$HOME/.znn` |
| Data directory (macOS) | `$HOME/Library/znn` |
| Data directory (Windows) | `%APPDATA%\znn` (or `%LOCALAPPDATA%\znn`) |
| P2P listen address | `0.0.0.0:35995` |
| HTTP JSON-RPC | `127.0.0.1:35997` |
| WebSocket JSON-RPC | `127.0.0.1:35998` |

> **Note on storage format:** `zenon-rs` v2 keeps the whole ledger in `zenon-store` under `<DataDir>/nom` (`state.db` + `history/` + `write_once/`) rather than `goleveldb`. It cannot read a `go-zenon` LevelDB data directory or a zenon-rs v1 `fjall` data directory: before creating any store file, `znnd` checks `nom/`, `cache/`, `consensus/` and `network/` and refuses to start when it finds either legacy layout without a v2 store. Use a fresh `--data` path (e.g., `./target/release/znnd --data ~/.znn-rs`).

### Configuration (`config.json`)

`znnd` reads `DataPath/config.json` (or `--config <path>`) with the settings that `go-zenon-v1` has. With a `Producer.Password` in it, `chmod 600` the file: `znnd` warns when others can access it. Example configuration for a Pillar validator or custom node:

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

- `znnd` refuses to start with a setting that no node can run with: a value of the wrong type, a port above `65535`, a negative peer limit, or an unknown `P2PBackend` or `PlasmaProfile`.
- `"SharedCacheBytes"` and `"HotCacheBytes"` set the sizes of the database page cache and of the state cache above it. Without them (or with `0`) they fit the host. With one of them set, the state cache is not larger than the page cache, which is 256 MiB unless configured.
- Omit `"Producer"` (or set it to `null`) to run a non-producing full node.
- Set `"P2PBackend": "libp2p"` when cold-syncing a network that has already activated `Libp2pSpork` and no longer accepts legacy DevP2P peers; the node then starts directly on the P2P-A stack (`/znn/eth/1`, `/znn/kad/1.0.0`) instead of legacy DevP2P.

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
| `--max-peers <N>` | Maximum P2P peers (`0` is the default, `60`) |
| `--http`, `--http-addr`, `--http-port` | Enable and bind HTTP JSON-RPC |
| `--ws`, `--ws-addr`, `--ws-port` | Enable and bind WebSocket JSON-RPC |
| `--loglevel <LVL>` | Log verbosity (`crit`, `error`, `warn`, `info`, `debug`, `trace`; any other name means `info`) |

A flag overrides `config.json` also when its value is empty: `--name=` chooses the default name. With `--host=` the node listens on all addresses. `--pprof` is accepted without effect.

`znnd` logs to stderr and prints nothing on stdout while it runs. `SIGINT` or `SIGTERM` stops it, a second signal ends it at once. When nobody reads its stderr, the node drops log lines and goes on. Its exit code is `0` after a stop, `1` after an error, and `2` when the state of the chain is uncertain, such as after a write to a full disk, or a spork is active that it does not know: do not restart it then before you have looked at the log.

---

## JSON-RPC & WebSocket API

`znnd` exposes the Zenon JSON-RPC 2.0 API over HTTP (`35997`) and WebSocket (`35998`), served by an in-tree pure-Tokio HTTP/1.1 + RFC 6455 WebSocket transport (`crates/zenon-node/src/rpc/transport/`). Batch limits are those of go-zenon-v1: a batch of more than `1,000` requests gets a single `-32600` `batch exceeds maximum of 1000 calls` error, and the call whose answer would take a batch response past `25,000,000` bytes and all later ones get `-32003` `response too large`:

```sh
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}'
```

Supported namespaces:

- `ledger.*` — momentums, account blocks, account info, unreceived/unconfirmed blocks, publish transactions, and WebSocket `ledger.subscribe` streams (`momentums`, `allAccountBlocks`, `accountBlocksByAddress`, `unreceivedAccountBlocksByAddress`).
- `stats.*` — `syncInfo`, `networkInfo`, `osInfo`, `processInfo`.
- `embedded.*` — `plasma`, `pillar`, `token`, `sentinel`, `swap`, `stake`, `accelerator`, `spork`, `htlc`, `ptlc`, `bridge`, and `liquidity`.

---

## Testing & Verification

### Workspace Build, Lint & Test Suite

```sh
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
python3 scripts/check_dag.py --phase 8      # crate DAG, 15 direct deps, <= 75 lockfile packages, 0 duplicates, pinned Actions
python3 test/bend/node_faults.py --check    # Bend overlay-fault catalog against the working tree (no build)
```

### Golden-Vector Differential Parity

Deterministic vectors generated from the real `go-zenon/dev` oracle live in [`testdata/vectors/`](testdata/vectors/) (`abi.json`, `chain.json`, `consensus.json`, `crypto_types.json`, `genesis.json`, `nom.json`, `p2p.json`, `patch_db.json`, `pow_dp.json`, `rlp.json`, `vm_scenarios.json`, `wallet.json`, and `bend_plasma_rewards_traces.json`) and are verified automatically during `cargo test --workspace`. `p2p.json` also pins the go-libp2p wire (`libp2p_wire`: Noise handshake payloads, Kademlia and Identify protobufs) now that `rust-libp2p` is gone. The vendored `wycheproof_chacha20_poly1305.json` (325 cases) checks the in-tree ChaCha20-Poly1305 used by Noise.

### Formal Verification (`Bend 2.0.40` + `Lean 4.34.0`)

`test/bend/` verifies 303 machine-checked laws across 11 suites (`ledger`, `escrow`, `plasma`, `rewards`, `arith_abi`, `storage_overlay`, `pool_recency`, `elections_index`, `bridge_swap`, `sync_reorg`, `selector_rpc`), 236 witnessed mutants, the Rust node against the Bend models (`zenon-node --test bend_laws` plus 13 layer-local trace runners), 48 deliberate node faults, and exhaustive trace equivalence. There is no fault-injection code in `crates/**`: `test/bend/node_faults.py` writes each fault into a throw-away hardlinked mirror of the workspace (`test/bend/.scratch/overlay-ws/`), never into the working tree:

```sh
# Formal proofs, Lean 4.34.0 kernel verdict, and all 236 witnessed mutants:
NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh

# Full 6-step pipeline (proofs + Lean verdict + mutants + node differential + 48 overlay faults + exhaustive):
test/bend/run.sh
```

See [`docs/BEND_LAWS.md`](docs/BEND_LAWS.md) for prerequisites, environment variables, and per-law documentation.

---

## Documentation

- [`PORTING.md`](PORTING.md) — Complete Go-to-Rust crate mapping, wire/Protobuf/RLP/ABI/storage/numeric parity rules, and spork specifications.
- [`OWNERSHIP.tsv`](OWNERSHIP.tsv) — Concurrency architecture, `L0`–`L7` lock ranks, startup/shutdown ordering.
- [`docs/ARCHITECTURE_UPGRADE_PLAN.md`](docs/ARCHITECTURE_UPGRADE_PLAN.md) — The v2 re-architecture (Phases 0–8): storage, numerics, P2P-A, RPC transport, lock hierarchy, release gates.
- [`docs/BEND_LAWS.md`](docs/BEND_LAWS.md) — Formal Bend 2.0.40 models, 303 laws in 11 suites, Lean kernel verification, mutants, and the 48 overlay faults.
- [`docs/MIXED_TESTNET_FUZZING.md`](docs/MIXED_TESTNET_FUZZING.md) — The 6-node mixed `go-zenon` / `zenon-rs` adversarial testbed.
- [`AGENTS.md`](AGENTS.md) — Engineering and verification standards for contributors.

---

## License

Workspace manifests declare `MIT` (`Cargo.toml`); `zenon-rs` is a behavioral port of [`zenon-network/go-zenon`](https://github.com/zenon-network/go-zenon) (GPL-3.0, reflected in `znnd license`).
