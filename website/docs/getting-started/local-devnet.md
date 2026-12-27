---
id: local-devnet
title: A Local Devnet
sidebar_position: 4
---

# A Local Devnet

`devnet-keygen` makes all that a devnet of six nodes needs: a wallet, a genesis, and a directory with the configuration and the network key for each node. It is the program of `go-zenon-v1` and makes the same devnet, so that nodes of both can run in it together.

```bash
./target/release/devnet-keygen --out devnet
```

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

Every node listens on port `35995` and expects `pillar` at `172.30.0.10`, as in a container network `172.30.0.0/24`. For nodes that share one address, change `ListenHost`, `ListenPort`, `HTTPPort`, `WSPort`, `Seeders` and `BootstrapPeers` in each `config.json`.

A node starts with its own directory:

```bash
./target/release/znnd --data devnet/nodes/pillar
```

The configurations name the other files by the path that you gave to `--out`. If it is a relative one, start the nodes from the same directory. In a container, the devnet has to be at the same path.

## Flags

| Flag | Default | Description |
|---|---|---|
| `--out` | `.` | Directory for the devnet |
| `--force` | `false` | Overwrites a devnet that is already there. Without it, a genesis, a wallet or a configuration that is there stops the program. The chain data of the nodes stays: delete it if the genesis is another one |
| `--timestamp` | `1700000000` | Time of the genesis in Unix seconds |
| `--plasma-profile` | `default` | Dynamic Plasma variables in the genesis: `default`, `flat`, `stress` or `high` |
| `--bind-all-rpc` | `false` | Opens the RPC of every node to all who can reach it. Only for a container network of its own. Otherwise it listens on `127.0.0.1` |
| `--verify-genesis` | | Checks a `genesis.json`, prints its hash and makes nothing |

The program ends with `0`, with `1` after an error and with `2` if the command line is wrong. An argument that is not UTF-8 is an error and ends it with `1`.
