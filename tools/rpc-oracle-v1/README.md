# rpc-oracle-v1

Generates `testdata/vectors/rpc_v1_*.json`: raw JSON-RPC requests with the exact bytes the
go-zenon-v1 server (`dev`, `5bc3368`) answers. `crates/zenon-node/tests/rpc_v1_parity.rs` replays
them against the Rust server and fails on any byte that differs.

```sh
GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/rpc-oracle-v1/run.sh                # write the vectors
GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/rpc-oracle-v1/run.sh --check-repro  # 0 diff against them
```

The `*_test.go` files belong to package `rpc_test` of go-zenon-v1 and only build inside its
`internal/rpc` directory; `run.sh` exports the pinned commit to a temporary directory and copies
them there. They reuse that package's own test environment. The one in `node/` belongs to
`internal/node`.

The vectors are made with Go 1.26, as go-zenon-v1's releases are; `run.sh` refuses any other
version, because Go 1.27's `encoding/json` answers with other bytes in places.

A scenario is a chain that go-zenon-v1 committed itself, dumped as momentum protobufs and state
patches, plus account blocks left in the pool and a list of request/response pairs. Contract
state that would take thousands of transactions to build is written straight into the genesis
patch with go-zenon-v1's own ABI encoders and key builders. Responses above 128 KiB are recorded
as length and SHA-256. Requests and responses are stored as text, or as hex when they are not
valid UTF-8.

`rpc_v1_block_params.json` has about a thousand parameters of `ledger.publishRawTransaction` with
the block that go-zenon-v1's parser makes of them, as protobuf, or its error.
`rpc_vectors_block_param_test.go` belongs to package `rpc` to reach that parser.

`rpc_v1_lost_momentum.json` is one more scenario, whose chain has lost a momentum. The Rust node's
append-only momentum log cannot lose one, so a unit test replays it on a store in memory.

`rpc_v1_ended.json` has what the methods that look at their context answer to a call that has
ended, asked on the chains of `rpc_v1_results.json`. A server does not start such a call; the
recording ends it right after go-zenon-v1's dispatcher has looked. It also has the answers to a
publish that ends before or while it waits for a reorg.

`rpc_v1_http.json` has whole HTTP connections: the bytes sent, the bytes that come back with the
`Date` value masked, and whether the connection is kept. A gzip reply is stored by its head and
uncompressed body. The same file lists how Go writes dates and takes request targets apart.

`rpc_v1_http_framing.json` shows where the server sees each request of a connection end: named and
random connections with pipelined, partly malformed requests that arrive in pieces, played to
go-zenon-v1's server and to a plain `net/http` server that echoes the request. A longer fuzz run
is another recording, replayed by the same test:

```sh
export GO_ZENON_V1_DIR=/path/to/go-zenon-v1
RPC_VECTORS_FRAMING_SEED=7 RPC_VECTORS_FRAMING_CASES=12000 tools/rpc-oracle-v1/run.sh --out /tmp/fuzz
RPC_FRAMING_VECTORS=/tmp/fuzz/rpc_v1_http_framing.json cargo test -p zenon-node --test rpc_v1_parity framing
```

`rpc_v1_letter_case.json` lists the lower case of every Unicode letter and the letters that Go's
`strings.EqualFold` takes for equal.

`rpc_v1_ws.json` has WebSocket conversations: each request with its answer, and the frames that
then go back and forth, up to who closes the connection and with which close frame. It also lists
which origins the `WSOrigins` rules admit.

`rpc_v1_network_info.json` has the network info of a node without a P2P server, and the `ip` that
go-zenon-v1 makes of the address of a peer.

The values that depend on the build (`version` and `commit` in `stats.processInfo`) are the test
binary's; the Rust test substitutes its own.
