---
id: plasma-setvars
title: Setting the Plasma Variables
sidebar_position: 4
---

# Setting the Plasma Variables

`plasma-setvars` shows the Dynamic Plasma variables of a chain, or changes them with the key of the chain's spork address. It talks to a node over JSON-RPC. It is the program of `go-zenon-v1`, with the same flags, output and exit codes.

Show the variables:

```bash
./target/release/plasma-setvars --rpc http://127.0.0.1:35997 --get
```

Change them on a [local devnet](../getting-started/local-devnet.md), where account `2` is the spork address. `--dry-run` does everything but the last step:

```bash
export ZNN_KEYFILE_PASSWORD=devnet
./target/release/plasma-setvars --rpc http://127.0.0.1:35997 --chain-id 69 \
  --profile stress --keyfile devnet/wallet/devnet-wallet.json --index 2 --dry-run
```

`DynamicPlasmaSpork` must be active, which it is not on a new devnet: without it, the program ends with `method not found in the abi`. It prints the old and the new variables, signs the block, mines if the account has not enough fused plasma, publishes, and waits until the contract has received the block and the node answers with the new variables. If they are already in place, it does nothing.

If the time is over after the block was published, the block may still get into the chain. Look with `--get` before you try again.

| Profile | `MaxBasePlasmaInMomentum` | `FusedPlasmaTarget` | `PowPlasmaTarget` |
|---|---|---|---|
| `default` | 4,200,000 | 1,050,000 | 1,050,000 |
| `flat` | 25,200,000 | 21,000,000 | 1,050,000 |
| `stress` | 25,200,000 | 10,500,000 | 1,050,000 |
| `high` | 31,500,000 | 25,200,000 | 1,050,000 |

:::warning No TLS
`https://` and `wss://` are refused, also the default `--rpc`, which is a public testnet node. Use a node on the same machine, or a tunnel to one: `ssh -N -L 35997:127.0.0.1:35997 <host>`.
:::

## Key and Password

The key comes from a key file with its password, or from a mnemonic. Give the password and the mnemonic in a file or in an environment variable; there is no flag for either itself. Line breaks at the end do not count. The program does not check who else can read these files: protect them with `chmod 600`.

## Flags

| Flag | Default | Description |
|---|---|---|
| `--rpc` | `https://testnet.zenon.info:35997` | The node: `http://` or `ws://`. A name and a password in the URL go with each request and are not printed. Write `/`, `?`, `#` and `@` in them as `%2F`, `%3F`, `%23` and `%40` |
| `--get` | `false` | Only shows the variables |
| `--profile` | `stress` | The new variables, see above |
| `--max-base`, `--fused-target`, `--pow-target`, `--max-pct`, `--denom` | | Single variables instead of those of the profile |
| `--chain-id` | | Stops if the node is on another chain. Needed for Alphanet, chain `1` |
| `--keyfile` | | Key file of the spork address |
| `--password-file` | | File with its password. It comes before `--password-env` |
| `--password-env` | `ZNN_KEYFILE_PASSWORD` | Variable with its password |
| `--mnemonic-file`, `--mnemonic-env` | | File or variable with a mnemonic, instead of a key file |
| `--index` | `0` | Which account of the key file or mnemonic |
| `--plasma-headroom` | `2` | How many times the lowest price to bid, as far as a block can pay it |
| `--dry-run` | `false` | Signs the block, but does not publish it |
| `--wait` | `true` | Waits for the new variables. `--wait=false` ends after publishing |
| `--timeout` | `1m30s` | Time for everything together, mining included |

| Exit code | Meaning |
|---|---|
| `0` | Done, or nothing to change |
| `1` | It did not work, or not in time |
| `2` | Wrong command line |
