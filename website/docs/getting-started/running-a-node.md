---
id: running-a-node
title: Running a Full Node
sidebar_position: 2
---

# Running a Full Node

`znnd` uses the same CLI flags, default ports, and `config.json` layout as `go-zenon`.

:::caution Separate Data Directory from `go-zenon`
`zenon-rs` stores chain state in a pure-Rust **`fjall` LSM** database rather than `goleveldb`. **Do not** point `zenon-rs` at an existing `go-zenon` data directory (`~/.znn` or `~/Library/znn`). Always pass a fresh `--data` path when running alongside `go-zenon`.
:::

## Start Syncing Mainnet

```bash
./target/release/znnd --data ~/.znn-rs
```

### Default Platform Paths & Ports

| Setting | Default Value |
|---|---|
| Data directory (Linux / Unix) | `$HOME/.znn` |
| Data directory (macOS) | `$HOME/Library/znn` |
| Data directory (Windows) | `%HOME%\AppData\Roaming\znn` (if non-empty or `%LOCALAPPDATA%` is unset), otherwise `%LOCALAPPDATA%\znn` |
| P2P listen address | `0.0.0.0:35995` |
| HTTP JSON-RPC | `127.0.0.1:35997` |
| WebSocket JSON-RPC | `127.0.0.1:35998` |

## Check Sync Progress

Query the local HTTP JSON-RPC endpoint while syncing:

```bash
# Sync state (currentHeight, targetHeight, state)
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"stats.syncInfo","params":[]}'

# Frontier momentum
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}'

# Connected peers
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"stats.networkInfo","params":[]}'
```

## Cold Syncing a Post-`Libp2pSpork` Network

On networks where `Libp2pSpork` is already active and legacy DevP2P peers are no longer available, set `"P2PBackend": "libp2p"` in `config.json` (matching upstream `go-zenon` PR `#121`) so `znnd` starts directly on the libp2p stack from `height = 1`:

```json
{
  "DataPath": "/path/to/znn-rs-data",
  "Net": {
    "P2PBackend": "libp2p",
    "ListenHost": "0.0.0.0",
    "ListenPort": 35995
  }
}
```

## Clean Shutdown

Send `SIGINT` (`Ctrl+C`) or `SIGTERM` to flush `fjall` write buffers and close P2P/RPC listeners cleanly. Abrupt process termination (`SIGKILL`) recovers from the `fjall` write-ahead log (tested in Phase 7A of the mixed-validator fuzz suite). Hardware power-loss recovery is not exercised by that test, and writes committed without an explicit `fsync` can still be lost on sudden power failure.
