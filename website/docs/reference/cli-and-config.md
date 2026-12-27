---
id: cli-and-config
title: CLI, Config & libznn FFI
sidebar_position: 3
---

# CLI, Configuration & `libznn` FFI

## CLI Usage

```bash
znnd [FLAGS] [SUBCOMMAND]
```

### Subcommands

| Subcommand | Description |
|---|---|
| `version` | Prints `znnd` version, architecture, Rust version, OS, and commit hash |
| `license` | Prints the GPL-3.0 license notice matching `go-zenon` |
| `help` / `h` | Displays root or per-subcommand usage |

### Flags

`znnd` parses all 19 flags from `go-zenon/app/flags.go` with Go `flag.FlagSet` semantics (`-flag` or `--flag`):

| Flag | Type | Default | Description |
|---|---|---|---|
| `--config` | string | `DataPath/config.json` | JSON node configuration file |
| `--data` | string | Platform default | Main Zenon data directory |
| `--wallet` | string | `DataPath/wallet` | Wallet keyfile directory |
| `--genesis` | string | *(embedded mainnet genesis)* | Explicit path to a custom `genesis.json` (when omitted and `GenesisFile` is unset, the built-in mainnet genesis is used; `DataPath/genesis.json` is not auto-loaded) |
| `--name` | string | `znn-node` | Node identity advertised to peers |
| `--host` | string | `0.0.0.0` | P2P listen address (IPv4 or bracketed IPv6) |
| `--port` | int | `35995` | P2P listen port |
| `--max-peers` | int | `60` | Max peers (`0` is the default) |
| `--max-pending-peers` | int | `10` | Max concurrent dial/handshake attempts |
| `--http` | bool | `true` *(effective; pass `--http=false` to disable)* | Enable/disable HTTP JSON-RPC server (omitting the flag keeps the node config default, which enables HTTP on `127.0.0.1:35997`) |
| `--http-addr` | string | `127.0.0.1` | HTTP JSON-RPC bind interface |
| `--http-port` | int | `35997` | HTTP JSON-RPC listen port |
| `--ws` | bool | `true` *(effective; pass `--ws=false` to disable)* | Enable/disable WebSocket JSON-RPC server (omitting the flag keeps the node config default, which enables WS on `127.0.0.1:35998`) |
| `--ws-addr` | string | `127.0.0.1` | WebSocket JSON-RPC bind interface |
| `--ws-port` | int | `35998` | WebSocket JSON-RPC listen port |
| `--loglevel` | string | `info` | Log level (`crit`, `error`, `warn`, `info`, `debug`, `trace`; any other name means `info`) |
| `--pprof`, `--pprof.addr`, `--pprof.port` | bool / str / u64 | `false` / `127.0.0.1` / `6060` | Accepted for CLI parity (logged as Go-specific) |

## `libznn` C-FFI Shared Library

`zenon-app` builds both an `rlib` and a `cdylib` (`libzenon_app.so` / `libzenon_app.dylib` / `zenon_app.dll`, packaged as `libznn-*` in release archives) exposing the embedded node C ABI:

```c
void RunNode(void);                             // start with config.json of the default data directory
int  RunNodeWithConfig(const char* config_json); // 0 = started, 1 = error
void StopNode(void);                            // no-op if no node is running
```

This matches `go-zenon/cmd/libznn` for embedding an in-process Zenon node in desktop/mobile wallet clients such as Syrius. The embedded node runs with `NodeFatalPolicy::ReturnError`, so a fatal halt (for example an unimplemented active spork) is reported to the host instead of calling `std::process::exit`, and every entry point catches Rust panics so they never unwind across `extern "C"`. This module is the only place in the workspace where `unsafe` code is allowed.
