---
id: pillar-validator
title: Pillar Validator Setup
sidebar_position: 3
---

# Pillar Validator Setup

`zenon-rs` supports full Pillar momentum production, dynamic content selection (`content_selector`), and hot-synced consensus schedules alongside `go-zenon-v1` Pillars.

:::warning Early Beta Validator Advisory
Before pointing a mainnet Pillar producer key at an early beta build, test extensively on a local devnet or testnet and keep verified offline backups of your keyfiles. Never run two nodes simultaneously with the same Pillar producer key.
:::

## 1. Place the Producer Keyfile

Place your encrypted Argon2id + AES-256-GCM producer keyfile (compatible 1:1 with `go-zenon-v1` and Syrius) inside your node's wallet directory (default: `<DataPath>/wallet/`).

## 2. Configure `config.json`

Create `<DataPath>/config.json`:

```json
{
  "DataPath": "/var/lib/znn-rs",
  "Name": "pillar-zenon-rs",
  "LogLevel": "info",
  "Producer": {
    "Address": "z1q...",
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
    "MaxPeers": 60,
    "MaxPendingPeers": 10
  }
}
```

:::info Secret Redaction
`Producer.Password` is wrapped in `zenon_node::node::Secret`, which prints `[redacted]` in the log. Protect the file itself with `chmod 600`: `znnd` warns at the start when others than its owner can access it.
:::

## 3. Launch & Verify Production

```bash
./target/release/znnd --config /var/lib/znn-rs/config.json
```

Verify peer connectivity and Pillar momentum counts via RPC:

```bash
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"embedded.pillar.getAll","params":[0,50]}'
```

## Quorum & Spork Safety

- **Peer Quorum (`MinPeers`):** If connected peers drop below `Net.MinPeers` (default `8` on mainnet), sync state transitions to `NotEnoughPeers` and Pillar momentum production pauses until peer quorum recovers. (`Net.MinConnectedPeers`, default `16`, controls outbound peer dialing targets.)
- **Unknown Spork Fail-Closed Halt:** If an unimplemented spork is activated on-chain, `zenon-rs` refuses to commit or produce blocks at `enforcementHeight` (rolling back any tentative `enforcementHeight` momentum and halting at `enforcementHeight - 1`). As with `go-zenon-v1`, the node then stops and `znnd` ends with exit code `2`: install a version that knows the spork before you start it again.
