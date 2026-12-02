---
id: json-rpc-api
title: JSON-RPC & WebSocket API
sidebar_position: 1
---

# JSON-RPC & WebSocket API

`znnd` exposes the full `go-zenon` JSON-RPC 2.0 interface over HTTP (default `127.0.0.1:35997`) and WebSocket (default `127.0.0.1:35998`).

## Quick Examples

### HTTP JSON-RPC (`curl`)

```bash
curl -s http://127.0.0.1:35997 \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}'
```

### WebSocket Subscriptions (`ledger.subscribe`)

```json
{"jsonrpc":"2.0","id":1,"method":"ledger.subscribe","params":["momentums"]}
```

Supported subscription topics:
- `momentums`
- `allAccountBlocks`
- `accountBlocksByAddress` (`["accountBlocksByAddress", "z1..."]`)
- `unreceivedAccountBlocksByAddress` (`["unreceivedAccountBlocksByAddress", "z1..."]`)

## RPC Namespaces

| Namespace | Key Methods |
|---|---|
| `ledger.*` | `getFrontierMomentum`, `getMomentumBeforeTime`, `getMomentumByHash`, `getMomentumsByHeight`, `getMomentumsByPage`, `getDetailedMomentumsByHeight`, `getAccountBlockByHash`, `getAccountBlocksByHeight`, `getAccountBlocksByPage`, `getAccountInfoByAddress`, `getUnreceivedBlocksByAddress` (max page size `50`), `getUnconfirmedBlocksByAddress`, `getFrontierAccountBlock`, `publishRawTransaction` |
| `stats.*` | `syncInfo`, `networkInfo`, `osInfo`, `processInfo`, `runtimeInfo`, `extraData` |
| `embedded.plasma.*` | `get`, `getEntriesByAddress`, `getRequiredFusionAmount`, `getRequiredPoWForAccountBlock` |
| `embedded.pillar.*` | `getAll`, `getByOwner`, `getByName`, `checkNameAvailability`, `getQsrRegistrationCost`, `getDepositedQsr`, `getDelegatedPillar`, `getUncollectedReward`, `getFrontierRewardByPage`, `getPillarEpochHistory` |
| `embedded.token.*` | `getAll`, `getByOwner`, `getByZts` |
| `embedded.sentinel.*` | `getAllActive`, `getByOwner`, `getDepositedQsr`, `getUncollectedReward`, `getFrontierRewardByPage` |
| `embedded.stake.*` | `getEntriesByAddress`, `getUncollectedReward`, `getFrontierRewardByPage` |
| `embedded.swap.*` | `getAssets`, `getAssetsByKeyIdHash`, `getLegacyPillars` |
| `embedded.accelerator.*` | `getAll`, `getProjectById`, `getPhaseById`, `getPillarVotes`, `getVoteBreakdown` |
| `embedded.spork.*` | `getAll` |
| `embedded.htlc.*` | `getById`, `getProxyUnlockStatus` |
| `embedded.ptlc.*` | `getById` |
| `embedded.bridge.*` | `getBridgeInfo`, `getAllNetworks`, `getNetworkInfo`, `getWrapTokenRequestById`, `getAllWrapTokenRequests`, `getUnwrapTokenRequestByHashAndLog`, `getAllUnwrapTokenRequests`, `getAllUnsignedWrapTokenRequests`, `getFeeTokenPair`, `getOrchestratorInfo`, `getSecurityInfo`, `getTimeChallengesInfo` |
| `embedded.liquidity.*` | `getLiquidityInfo`, `getLiquidityStakeEntriesByAddress`, `getUncollectedReward`, `getFrontierRewardByPage`, `getSecurityInfo`, `getTimeChallengesInfo` |

## Server Limits & Hardening

Default RPC limits (configurable in `config.json` under `"RPC"`):

| Limit | Default |
|---|---:|
| `MaxConcurrentHTTPRequests` | `256` |
| `MaxHTTPConnections` | `1024` |
| `MaxWSConnections` | `1024` |
| `MaxSubscriptionsPerConn` | `64` |
| `MaxSubscriptions` | `4096` |

### Fixed Protocol & Codec Limits

In addition to configurable `"RPC"` fields, the JSON-RPC codec enforces fixed built-in caps matching `go-zenon` (not overridable via `config.json`):

- **Max batch requests per call (`MAX_BATCH_REQUESTS`):** `1,000` (PR `#89`).
- **Max batch response size (`MAX_BATCH_RESPONSE_BYTES`):** `25,000,000` bytes.
