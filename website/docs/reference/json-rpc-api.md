---
id: json-rpc-api
title: JSON-RPC & WebSocket API
sidebar_position: 1
---

# JSON-RPC & WebSocket API

`znnd` exposes the JSON-RPC 2.0 interface of `go-zenon-v1` over HTTP (default `127.0.0.1:35997`) and WebSocket (default `127.0.0.1:35998`).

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

Every notification carries the events of one momentum, as a list. A connection may be 256
notifications behind; further ones are lost, so a client that reads slowly should compare heights.

## RPC Namespaces

| Namespace | Key Methods |
|---|---|
| `ledger.*` | `getFrontierMomentum`, `getMomentumBeforeTime`, `getMomentumByHash`, `getMomentumsByHeight`, `getMomentumsByPage`, `getDetailedMomentumsByHeight`, `getAccountBlockByHash`, `getAccountBlocksByHeight`, `getAccountBlocksByPage`, `getAccountInfoByAddress`, `getUnreceivedBlocksByAddress` (max page size `50`), `getUnconfirmedBlocksByAddress`, `getFrontierAccountBlock`, `publishRawTransaction` |
| `stats.*` | `syncInfo`, `networkInfo`, `osInfo`, `processInfo` |
| `embedded.plasma.*` | `get`, `getEntriesByAddress`, `getRequiredPoWForAccountBlock`, `getVariables` |
| `embedded.pillar.*` | `getAll`, `getByOwner`, `getByName`, `checkNameAvailability`, `getQsrRegistrationCost`, `getDepositedQsr`, `getDelegatedPillar`, `getUncollectedReward`, `getFrontierRewardByPage`, `getPillarEpochHistory`, `getPillarsHistoryByEpoch` |
| `embedded.token.*` | `getAll`, `getByOwner`, `getByZts` |
| `embedded.sentinel.*` | `getAllActive`, `getByOwner`, `getDepositedQsr`, `getUncollectedReward`, `getFrontierRewardByPage` |
| `embedded.stake.*` | `getEntriesByAddress`, `getUncollectedReward`, `getFrontierRewardByPage` |
| `embedded.swap.*` | `getAssets`, `getAssetsByKeyIdHash`, `getLegacyPillars` |
| `embedded.accelerator.*` | `getAll`, `getProjectById`, `getPhaseById`, `getPillarVotes`, `getVoteBreakdown` |
| `embedded.spork.*` | `getAll` |
| `embedded.htlc.*` | `getById`, `getProxyUnlockStatus` |
| `embedded.ptlc.*` | `getById`, `getReclaimLockById` |
| `embedded.bridge.*` | `getBridgeInfo`, `getAllNetworks`, `getNetworkInfo`, `getWrapTokenRequestById`, `getAllWrapTokenRequests`, `getAllWrapTokenRequestsByToAddress`, `getAllWrapTokenRequestsByToAddressNetworkClassAndChainId`, `getUnwrapTokenRequestByHashAndLog`, `getAllUnwrapTokenRequests`, `getAllUnwrapTokenRequestsByToAddress`, `getAllUnsignedWrapTokenRequests`, `getFeeTokenPair`, `getOrchestratorInfo`, `getSecurityInfo`, `getTimeChallengesInfo` |
| `embedded.liquidity.*` | `getLiquidityInfo`, `getLiquidityStakeEntriesByAddress`, `getUncollectedReward`, `getFrontierRewardByPage`, `getSecurityInfo`, `getTimeChallengesInfo` |

## Server Limits & Hardening

Default RPC limits (configurable in `config.json` under `"RPC"`):

| Limit | Default |
|---|---:|
| `MaxConcurrentHTTPRequests` | `256` |
| `MaxConcurrentWSRequests` | `256` |
| `MaxHTTPConnections` | `1024` |
| `MaxWSConnections` | `1024` |
| `MaxSubscriptionsPerConn` | `64` |
| `MaxSubscriptions` | `4096` |

### Listeners

HTTP and WebSocket have a listener each, so they need different ports or different hosts. As in go-zenon-v1, `0.0.0.0` and `::` both stand for all IPv4 and IPv6 addresses, and a name that has an IPv4 address is only bound to that one. An IPv6 address is written without brackets (`::1`).

Known difference: go-zenon-v1 clears the socket option `IPV6_V6ONLY` before it binds a wildcard address, while `zenon-rs` relies on the default of the system. Where that is set (Windows, FreeBSD, or Linux with `net.ipv6.bindv6only=1`), a wildcard only takes IPv6 connections. To serve IPv4 there, set `HTTPHost` and `WSHost` to an IPv4 address of the machine. The same goes for the legacy P2P backend and `ListenHost` in `"Net"`, which is `0.0.0.0` by default: without a specific IPv4 address there, no peer can connect to the node over IPv4, and its discovery finds no IPv4 peers. The node still dials IPv4 seeders.

### Fixed Protocol & Codec Limits

In addition to configurable `"RPC"` fields, the JSON-RPC codec enforces fixed built-in caps matching `go-zenon-v1` (not overridable via `config.json`):

- **Max batch requests per call (`MAX_BATCH_REQUESTS`):** `1,000` (PR `#89`). A larger batch gets a single `-32600` `batch exceeds maximum of 1000 calls` error.
- **Max batch response size (`MAX_BATCH_RESPONSE_BYTES`):** `25,000,000` bytes. The call whose answer would take the response past this budget and each later call in the batch get `-32003` `response too large`; the later ones do not run.
- **Max HTTP request body (`MAX_REQUEST_CONTENT_LENGTH`):** `5 MiB`; a longer one gets `413` `request body too large`.
- **Max WebSocket message (`WS_MESSAGE_SIZE_LIMIT`):** `15 MiB`, counted across fragments (close code `1009` when exceeded).

### HTTP Requests

A request is checked in this order, and the first check that fails answers it:

1. The host must be an IP address or listed in `HTTPVirtualHosts` (`*` allows every host): `403` `invalid host specified`.
2. The path must be `/`: `404` `404 page not found`.
3. `OPTIONS` gets `204`, an empty `GET` gets `200`. Other methods than `POST`, `GET`, `PATCH` and `HEAD` get `405` `method not allowed`.
4. At most `MaxConcurrentHTTPRequests` requests are served at once: `503` with error `-32005` `too many concurrent requests`.
5. `Content-Type` must be `application/json`, `application/json-rpc` or `application/jsonrequest`: `415` `unsupported media type: application/json required`.

An origin that is listed in `HTTPCors` may read the reply. An entry is a whole origin or `*`; patterns such as `https://*.example` match nothing.

### WebSocket Connections

A WebSocket connection is opened by a `GET /` with the headers of RFC 6455; any other request to the WebSocket port is answered from its head and loses its connection. A request without an `Origin` header, which no browser sends, is always served. For the others `WSOrigins` decides:

| `WSOrigins` | Admits |
|---|---|
| empty | `http://localhost` and `http://<name of this machine>`, on any port |
| `*` | every origin |
| `none` | no origin |
| `https://app.example`, `app.example`, `https://app.example:8443` | that host, with that scheme and port if the entry has them |

The server sends a ping every 60 seconds and closes a connection that has sent nothing for 135 seconds, a frame that takes longer than 30 seconds, and a client that does not take a frame within 10 seconds. A message that is cut off, or that is not JSON (`-32700`), ends the connection.

## Transport

The JSON-RPC server (`crates/zenon-node/src/rpc/server/`, a port of Go's `rpc/server`) runs on an in-tree pure-Tokio transport in `crates/zenon-node/src/rpc/transport/`, which replaced `axum`, `tokio-tungstenite` and `reqwest` in v2:

| Module | Role |
|---|---|
| `conn.rs`, `http.rs` | HTTP/1.1 server connection loop: keep-alive, chunked bodies with Go `net/http` framing rules, read/idle/write timeouts, graceful and forced shutdown, `101` upgrades |
| `ws.rs` | RFC 6455 WebSocket framing (masking, fragmentation, control frames, size limits, read deadlines), server handshake, and client `connect` |
| `gzip.rs` | gzip response encoding (fixed-Huffman deflate) |
| `client.rs`, `url.rs` | Small localhost HTTP/1.1 client and `http://` / `ws://` URL parser, used by tests and the mixed-validator fuzzer |
| `sha1.rs` | SHA-1 for the WebSocket accept key only |

On shutdown the node stops accepting RPC requests and cancels those in flight. Connections get `1 s` to end before they are closed, and storage is closed once no handler runs anymore.
