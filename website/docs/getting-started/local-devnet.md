---
id: local-devnet
title: A Local Devnet
sidebar_position: 4
---

# A Local Devnet

`devnet-keygen` makes all that a devnet of six nodes needs: a wallet, a genesis, and a directory with the configuration and the network key for each node. It is the program of `go-zenon-v1` and makes the same devnet, so that nodes of both can run in it together.

```bash
./target/release/devnet-keygen --out "$PWD/devnet"
```

Always give `--out` as an absolute path. The configurations name the wallet, the genesis and the directory of each node by it, and a node looks for a relative key file below its wallet directory. With `--out devnet`, or without `--out`, the three Pillars end with `open producer keyfile`. It is the same with `go-zenon-v1`.

| Path in `devnet/` | What it is |
|---|---|
| `genesis.json` | Chain `69` with three Pillars and ten accounts. All sporks are off |
| `wallet/devnet-wallet.json` | Key file of the ten accounts. The password is `devnet` |
| `nodes/<name>/config.json` | Configuration of a node |
| `nodes/<name>/network-private-key` | Its network key |

:::danger Everybody knows these keys
They are the same each time, and in the source code. Never use them on a network that matters.
:::

| Node | Address | Role |
|---|---|---|
| `pillar` | `172.30.0.10` | Pillar. All the others connect to it first |
| `rpc` | `172.30.0.11` | Node without a Pillar |
| `pillar2`, `pillar3` | `172.30.0.12`, `172.30.0.13` | Pillars |
| `observer`, `syncnode` | `172.30.0.14`, `172.30.0.15` | Nodes without a Pillar |

Every node listens on port `35995` and expects `pillar` at `172.30.0.10`, as in a container network `172.30.0.0/24`. For nodes that share the address `127.0.0.1`, change in each `config.json`:

- `ListenHost` to `127.0.0.1`;
- `ListenPort`, `HTTPPort` and `WSPort`, which are `35995`, `35997` and `35998` in all of them, to ports that no other node has: for example 10 more for each node;
- the address and the port in `Seeders` and `BootstrapPeers` to those of `pillar`, and nothing else in them. `pillar` itself has none.

A node starts with its own directory:

```bash
./target/release/znnd --data "$PWD/devnet/nodes/pillar"
```

The devnet cannot be moved: the paths in the configurations stay those of `--out`. In a container, it has to be at the same path.

Start `pillar` first and then the others. Soon all of them have a new momentum every 10 seconds:

```bash
curl -s http://127.0.0.1:35997 -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}'
```

## Flags

| Flag | Default | Description |
|---|---|---|
| `--out` | `.` | Directory for the devnet, as an absolute path |
| `--force` | `false` | Overwrites a devnet that is already there. Without it, a genesis, a wallet or a configuration that is there stops the program. The chain data of the nodes stays: delete it if the genesis is another one |
| `--timestamp` | `1700000000` | Time of the genesis in Unix seconds |
| `--plasma-profile` | `default` | Dynamic Plasma variables in the genesis: `default`, `flat`, `stress` or `high` |
| `--bind-all-rpc` | `false` | Opens the RPC of every node to all who can reach it. Only for a container network of its own. Otherwise it listens on `127.0.0.1` |
| `--verify-genesis` | | Checks a `genesis.json`, prints its hash and makes nothing |

The program ends with `0`, with `1` after an error and with `2` if the command line is wrong. An argument that is not UTF-8 is an error and ends it with `1`.
