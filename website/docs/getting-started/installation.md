---
id: installation
title: Installation & Building
sidebar_position: 1
---

# Installation & Building

`zenon-rs` compiles entirely in pure Rust with no C/C++ LevelDB or RocksDB dependencies.

## Prerequisites

| Requirement | Minimum Version | Notes |
|---|---|---|
| Rust toolchain | `1.90` | Defined in workspace `Cargo.toml` (`rust-version = "1.90"`) |
| `cargo`, `clippy`, `rustfmt` | Matching toolchain | Installed via `rustup` |
| Git | Any modern version | Used for commit metadata & submodules |

Install Rust via [rustup](https://rustup.rs/) if needed:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup update stable
rustc --version
```

## Build from Source

Clone the repository and build all release binaries and libraries with `--locked` so `Cargo.lock` versions are pinned deterministically:

```bash
git clone https://github.com/0x3639/zenon-rs.git
cd zenon-rs
cargo build --release --locked
```

### Build Outputs

| Artifact | Path | Purpose |
|---|---|---|
| `znnd` | `target/release/znnd` | Main full-node and Pillar validator daemon |
| `devnet-keygen` | `target/release/devnet-keygen` | Makes a [local devnet](local-devnet.md): wallet, genesis and the configuration of six nodes |
| `plasma-setvars` | `target/release/plasma-setvars` | [Shows or sets](../reference/plasma-setvars.md) the Dynamic Plasma variables of a chain |
| `genesishash` | `target/release/genesishash` | Computes the genesis momentum hash of any `genesis.json` |
| `libznn` | `target/release/libzenon_app.{so,dylib}`, `zenon_app.dll` on Windows | C-FFI shared library (`RunNodeWithConfig` parity) |

To build only the node binary:

```bash
cargo build --release --locked -p zenon-app --bin znnd
```

## Verify Installation

```bash
./target/release/znnd version
./target/release/znnd --help
```

## Pre-Built Early Beta Binaries

Early beta testing binaries for `linux-amd64`, `linux-arm64`, `darwin-amd64`, `darwin-arm64`, `darwin-universal`, and `windows-amd64` (with `SHA256CHECKSUMS.txt`) are published on the [GitHub Releases](https://github.com/0x3639/zenon-rs/releases) page for tagged beta releases. Always verify checksums before running downloaded archives:

```bash
# Linux
sha256sum -c SHA256CHECKSUMS.txt --ignore-missing

# macOS
shasum -a 256 -c SHA256CHECKSUMS.txt --ignore-missing
```
