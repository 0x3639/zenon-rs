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
| `rollback` | Takes the chain of a stopped node back to an earlier momentum ([guide](../getting-started/running-a-node.md#rolling-the-chain-back)) |
| `version` | Prints the version and the commit |
| `license` | Prints the GPL-3.0 license notice |
| `help` / `h` | Displays root or per-subcommand usage |

### Flags

`znnd` has the flags of `go-zenon-v1` and reads them like Go's `flag` package (`-flag` or `--flag`). The defaults below are the ones in effect without a configuration file:

| Flag | Type | Default | Description |
|---|---|---|---|
| `--config` | string | `DataPath/config.json` | JSON node configuration file |
| `--data` | string | Platform default | Main Zenon data directory |
| `--wallet` | string | `DataPath/wallet` | Wallet keyfile directory |
| `--genesis` | string | *(embedded mainnet genesis)* | Explicit path to a custom `genesis.json` (when omitted and `GenesisFile` is unset, the built-in mainnet genesis is used; `DataPath/genesis.json` is not auto-loaded) |
| `--name` | string | `znn-node` | Node identity advertised to peers |
| `--host` | string | `0.0.0.0` | P2P listen address. IPv6 without brackets: `::1`, not `[::1]` |
| `--port` | int | `35995` | P2P listen port |
| `--max-peers` | int | `60` | Max peers (`0` is the default) |
| `--max-pending-peers` | int | `10` | Max concurrent dial/handshake attempts |
| `--http` | bool | `true` *(effective; pass `--http=false` to disable)* | Enable/disable HTTP JSON-RPC server (omitting the flag keeps the node config default, which enables HTTP on `127.0.0.1:35997`) |
| `--http-addr` | string | `127.0.0.1` | HTTP JSON-RPC bind interface |
| `--http-port` | int | `35997` | HTTP JSON-RPC listen port |
| `--ws` | bool | `true` *(effective; pass `--ws=false` to disable)* | Enable/disable WebSocket JSON-RPC server (omitting the flag keeps the node config default, which enables WS on `127.0.0.1:35998`) |
| `--ws-addr` | string | `127.0.0.1` | WebSocket JSON-RPC bind interface |
| `--ws-port` | int | `35998` | WebSocket JSON-RPC listen port |
| `--loglevel` | string | `info` | Log level: `crit` or `critical`, `error` or `err`, `warn` or `warning`, `info`, `debug` or `trace` (the same), in upper or lower case. Any other name means `info` |
| `--plasma-profile` | string | `default` | Dynamic Plasma profile of a testnet (`default`, `flat`, `stress`, `high`; refused on Alphanet) |
| `--pprof`, `--pprof.addr`, `--pprof.port` | bool / str / int | `false` / `127.0.0.1` / `6060` | Accepted without effect, with a warning on stderr: there is no Go runtime to profile |

### Flags of `rollback`

`--config` and `--data` may stand before or after `rollback`. No other flag of the node may come with it.

| Flag | Type | Default | Description |
|---|---|---|---|
| `--height` | uint | *(none)* | Height to go back to, at least `1`, the genesis. Either this or `--blocks` is needed |
| `--blocks` | uint | *(none)* | How many momentums to take back |
| `--dry-run` | bool | `false` | Checks everything and prints the plan, but changes nothing |
| `--rebuild-cache` | bool | `false` | Rebuilds a chain cache that can't go back to the new height at once, not at the next start |
| `--compact` | bool | `false` | Gives the disk space of what was deleted back |
| `--chunk-size` | uint | `256` | Momentums per commit, at most `65536` |

### Output, signals and exit codes

`znnd` logs to stderr and prints nothing on stdout while it runs. `SIGINT` or `SIGTERM` stops it, a second signal ends it at once. When nobody reads its stderr, such as a full pipe, the node drops log lines and goes on.

| Exit code | Meaning |
|---|---|
| `0` | The node was stopped, or a command was carried out |
| `1` | A wrong command line or configuration, a failed start or stop, a second signal, or a rollback that was refused or did not finish |
| `2` | The state of the chain is uncertain, or a spork is active that this version does not know. It is also uncertain when something could not be written to disk, such as a full one, even if that only shows while the node stops. The last line names the error of the disk. Once that is solved, the node goes on from what is on disk. After a panic the node stops with `2` as well |
| `3` | `help` with an unknown topic |

## `libznn` C-FFI Shared Library

`zenon-app` builds both an `rlib` and a `cdylib` (`libzenon_app.so` / `libzenon_app.dylib` / `zenon_app.dll`, packaged as `libznn-*` in release archives) exposing the embedded node C ABI:

```c
void RunNode(void);                             // start with config.json of the default data directory
int  RunNodeWithConfig(const char* config_json); // 0 = started, 1 = error
void StopNode(void);                            // no-op if no node is running
```

This matches `cmd/libznn` of `go-zenon-v1` for embedding an in-process Zenon node in desktop/mobile wallet clients such as Syrius. A fatal halt (for example an unimplemented active spork) stops the node with a line on stderr and never ends the host process, and every entry point catches Rust panics so they never unwind across `extern "C"`. This module is the only place in the workspace where `unsafe` code is allowed.
