---
id: running-a-node
title: Running a Full Node
sidebar_position: 2
---

# Running a Full Node

`znnd` uses the same CLI flags, default ports, and `config.json` layout as `go-zenon-v1`.

:::caution Separate Data Directory from a Go Node
`zenon-rs` v2 keeps the whole ledger in **`zenon-store`** (`<DataDir>/nom/state.db`, `nom/history/`, `nom/write_once/`) in a format of its own. It cannot read an existing data directory of `go-zenon-v1` or `go-zenon` (`~/.znn` or `~/Library/znn`, which is also the default of `zenon-rs`) or of zenon-rs v1: `znnd` detects them in `nom/`, `cache/`, `consensus/` or `network/` and refuses to start instead of creating an empty ledger next to it. Always pass a fresh `--data` path when running alongside a Go node.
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

On networks where `Libp2pSpork` is already active and legacy DevP2P peers are no longer available, set `"P2PBackend": "libp2p"` in `config.json` (matching upstream `go-zenon` PR `#121`) so `znnd` starts directly on the post-spork P2P-A stack (`/znn/eth/1`, `/znn/kad/1.0.0`) from `height = 1`:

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

Send `SIGINT` (`Ctrl+C`) or `SIGTERM` for a graceful `Node::stop`: the Pillar producer stops first, the HTTP/WebSocket RPC servers cancel the calls in flight, close their connections after `1 s` and wait until no call runs, P2P shuts down, and the Stage-5 flusher writes and `fdatasync`s every staged momentum before the store closes. A second signal ends the process at once.

After an abrupt `SIGKILL`, the store reopens at its last committed `redb` transaction and `HeightLog` truncates any tail that transaction did not cover; momentums that were still staged in memory are fetched again from peers. `crates/zenon-store/tests/sigkill_chaos.rs` exercises this with real `kill -9` crashes, and Phase 7A of the mixed-validator fuzz suite kills live nodes mid-production. Hardware power-loss recovery is not exercised by either test.

The chain cache (fused plasma and the heights of the sporks) can be computed from the ledger. The node checks it when it starts, before it opens RPC and P2P. A cache that is ahead of the chain goes back. One that is behind gets the rest. One that is missing, on another branch, or at a momentum that can't be decoded is made again from the genesis. So is one that could go back by fewer than 30 momentums, the longest reorganization that a node follows. (A cache keeps what it needs to go back by 100, and uses it up when it does.) Damaged rows in a cache at the right momentum are not noticed ([how to force a rebuild](#rolling-the-chain-back)).

A rebuild from the genesis takes about 16 seconds for 1,000,000 momentums without account blocks, and 12 seconds for 200,000 with three blocks each, on a fast disk. The log says when it begins, every 10 seconds which height it has reached, and when it is done. After one signal, the node finishes the rebuild and the rest of its start, and then stops. A second one ends it at once. Both are safe, and so is `SIGKILL`: the next start goes on where this one stopped.

## Rolling the Chain Back

`znnd rollback` takes the chain of a stopped node back to an earlier momentum. The next start syncs again from there. What it deletes can only come back from peers, so look at the plan first:

```bash
znnd --data ~/.znn-rs rollback --height 100000 --dry-run   # checks everything, changes nothing
znnd --data ~/.znn-rs rollback --height 100000
znnd --data ~/.znn-rs rollback --blocks 50 --compact       # also gives the disk space back
```

- **Stop the node first.** The command refuses to work on a data directory that a node uses.
- **Nothing is changed before everything is checked:** the newest momentum, the genesis, the target, and that each momentum in between can be taken back. Only the lock files `.lock` and `nom/LOCK` are made if they are missing, and only the owner can open the data directory afterwards (mode `0700`), as after a start of the node. That also goes for `--dry-run`. A wrong path is an error too, and never leads to the default directory.
- **It can be interrupted.** The chain goes back in steps of `--chunk-size` momentums, each of them one commit. After a signal, a `SIGKILL` or a crash, run it again with the same `--height`. A node that is started instead goes on from the height that was reached, not from the target. Do not use `--blocks` for that: it counts from where the chain is now. A signal ends the command after the commit it is at, but once `--compact` has begun, only a second signal does.
- **Exit code** `1` means that it was refused or did not finish; the last line on stderr says why. If something was changed by then, it also says how to go on. `2` means that the database does not end with the momentum it names.

The line `cache:` of its output tells what happens to the chain cache:

| `cache:` | Meaning |
|---|---|
| `popped` | It went back with the chain. After 71 to 100 momentums it is also made again from the genesis, because it could go back by fewer than 30 more. That takes as long as a rebuild |
| `reset` | It can't go back that far, or not to this branch. It is empty now, and the next start rebuilds it |
| `rebuilt` | It was made again (`--rebuild-cache`) |
| `kept-prefix` | It is behind the new height already. The next start adds the rest |
| `already-aligned`, `unchanged` | There was nothing to do |

To **force a rebuild of the chain cache**, for example because its rows are damaged, roll back by more than 100 momentums: `znnd rollback --blocks 101`. The next start rebuilds it, or the command does so right away with `--rebuild-cache`. That flag alone does not rebuild a cache that is at the newest momentum of the chain (`already-aligned`).
