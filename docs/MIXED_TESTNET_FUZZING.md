# Go and Rust Nodes in One Network (`3 go-zenon-v1 + 3 zenon-rs`)

The suite in [`crates/zenon-node/examples/mixed_testnet_fuzzer/`](../crates/zenon-node/examples/mixed_testnet_fuzzer/) runs three pillars of [`go-zenon-v1`](https://github.com/zenon-network/go-zenon-v1) (commit `0839de28`: `dev` with pull request #239) and three of `zenon-rs` in one network of their own. It tries to make them disagree: with blocks that break a rule, broken RPC requests, a hostile peer, crashes, forks, rollbacks, and sporks that are activated while the network runs.

Two things make it more than a network that happens to run:

- **Answers are compared whole.** After every phase each of the six nodes gets the same few thousand questions, and the answers have to be the same byte for byte. There is no list of fields that are looked at, and no rounding or "close enough".
- **State is compared whole.** Whenever nodes are down, every entry of their state is compared, key and value.

What differs on purpose is listed in [section 5](#5-what-may-differ), with the check that it differs only so.

Results are in [section 7](#7-results). Everything before 2026-12-28 was run against `go-zenon` `175f3056`, which is no longer the reference; those results are kept as history.

---

## 1. The Network

| Role | Nodes | Notes |
|---|---|---|
| Pillars | `go1` `go2` `go3` `rs1` `rs2` `rs3` | Six genesis pillars with keys that are always the same |
| A seventh pillar | none | Registered in phase 3 without a producer: its slots stay empty |
| Hostile peer | made in the suite | One new identity for each attack of phase 6 |
| Side nets | up to 18 nodes | Phases 8, 9 and 10: bridge, three nets with the same keys, pairs of source and taker |

- Chain id `69`, a genesis of its own, only `127.0.0.1`, no seeders. The nodes never see `~/.znn`.
- The mnemonic is in [`cluster.rs`](../crates/zenon-node/examples/mixed_testnet_fuzzer/cluster.rs) and only for this network. It gives the owners and producers of the pillars, the spork address and 24 users.
- `accelerator`, `htlc` and `bridge-and-liquidity` are active from the start. `libp2p`, `dynamic-plasma`, `ptlc`, `embedded-refund` and `epoch-reward-terms` are activated in phase 2.
- The genesis lies one epoch less ten minutes back. Epoch 0 ends ten minutes after the start, so `Update()` pays the rewards of a real epoch in phase 9.
- Ports from `--base-port` on: `+0` to `+52` for the validators (P2P, HTTP and WebSocket of validator `i` at `+10i`, `+10i+1`, `+10i+2`), `+60` to `+242` for the side nodes.

## 2. Building

```sh
# go-zenon-v1, its state dump, and its own suite; needs Go 1.26
git clone https://github.com/zenon-network/go-zenon-v1.git /tmp/go-zenon-v1
git -C /tmp/go-zenon-v1 fetch origin pull/239/head
tools/go-v1-mixed-testnet/build.sh /tmp/go-zenon-v1 /tmp/v1

ZENON_GIT_COMMIT=$(git rev-parse HEAD) cargo build --release --locked -p zenon-app --bin znnd
cargo build --release --locked -p zenon-node --example mixed_testnet_fuzzer
```

Without `ZENON_GIT_COMMIT` a Rust node has no commit to name in `stats.processInfo`, which is a finding.

`build.sh` copies the checkout and changes nothing in it. It gives `bin/znnd`, `bin/statedump` (writes the state of a stopped node as text; the source is in [`tools/go-v1-mixed-testnet/`](../tools/go-v1-mixed-testnet/)) and `bin/v1-fuzzer`.

## 3. Running

```sh
./target/release/examples/mixed_testnet_fuzzer \
  --go-znnd /tmp/v1/bin/znnd --go-statedump /tmp/v1/bin/statedump \
  --rs-znnd ./target/release/znnd \
  --work-dir /tmp/zenon-mixed --base-port 41000 --seed 1337
```

| Flag | Default | |
|---|---|---|
| `--go-znnd`, `--go-statedump`, `--rs-znnd` | `/tmp/zenon-live-sync/…`, `./target/release/znnd` | The programs |
| `--work-dir` | `/tmp/zenon-mixed-fuzz` | Everything the run writes. An old one is replaced only if the suite made it |
| `--base-port` | `39100` | First of about 250 ports |
| `--seed` | `1337` | Chooses the calls, broken calls and races. The timing of a live network stays its own |
| `--abi-fuzz-rounds` | `240` | Broken contract calls in phase 4 |
| `--start-phase`, `--max-phase` | `1`, `11` | A part of the run; from a later phase on with the `--work-dir` of an earlier run |
| `--compare-only` | | Starts nothing: puts all questions to the six nodes that already run there |
| `--compare-state-only` | | Starts nothing: compares the state of the six nodes in `--work-dir`, which must not run |
| `--hostile-peer-only <text>` | | Starts nothing: the attacks of phase 6 with this text in their name, `""` for all |

A run takes about 80 minutes and needs a machine that does little else: slots are 10 s, and phase 9 runs 18 nodes. It ends with an exit code other than 0 if there is any finding above `INFO`, and so do the three flags that start nothing.

In the work directory are `report.json`, the log and data directory of every node, `hostile_peer.json` (what the nodes did in each attack), and for every difference a file with both sides: `DIFFERENT_*.json`, `SPLIT_*.json`, `state_*.txt`.

**go-zenon-v1's own suite** is a second judge that knows nothing of ours. With two nodes each of `go-zenon` (the commit that its documentation names), `go-zenon-v1` and `zenon-rs`:

```sh
/tmp/v1/bin/v1-fuzzer --ref-znnd <go-zenon znnd> --v1-znnd /tmp/v1/bin/znnd \
  --rs-znnd ./target/release/znnd --work-dir /tmp/zenon-3way --base-port 41000 --seed 1337
```

## 4. What Is Compared

**After every phase, between all nodes that run** (`compare.rs`), at a moment at which all have the same last momentum:

- the detailed momentums from genesis on, with every field and every block;
- the account chain, the unreceived and unconfirmed blocks, plasma and required plasma of every account that the chain has seen;
- every account block and every momentum by its hash;
- every read-only method of all twelve contracts, for every account, id, name, token and page that the chain gives rise to;
- every one of the 82 methods with parameters that are missing, too many, of a wrong type or out of range. The suite fails if a method is never asked;
- `stats.osInfo`, `stats.processInfo` and `stats.networkInfo` (`stats.rs`): the HTTP status, the names, order and types of all fields, and the values wherever they do not belong to one process.

Each time a question whose answers must differ (`stats.processInfo`) goes the same way, to see that a difference would be noticed.

`go-zenon-v1` gives every one of these questions the HTTP status 200, also if it refuses it. Any other status is a finding, even if all nodes give it.

Most questions go out in batches of 48. If the answers to a batch differ, each of its questions is asked alone to find the one that is the reason. If none is, the batch itself is a finding, with both whole answers. What is asked again before it counts is in [section 5](#5-what-may-differ).

**When nodes are down** (`state.rs`): height and hash of the last momentum, and every entry of the state behind it. That is what the RPC methods do not show: mailboxes, contract variables, the entries of every index. Fewer than two nodes, or a state without an entry, is an error.

**Blocks that are refused**: the code and the whole text of both nodes.

**WebSocket** (`events.rs`): the texts of all four kinds of subscriptions on all six nodes while phase 3 runs, and the answers to the subscriptions.

**A hostile peer** (`phases_wire.rs`): both nodes doing the same is not enough, since they also do the same when an attack never gets to the code that it is made for. So each attack in `attacks.rs` says what `go-zenon-v1` does: every message of the node to the byte, its status with hash and difficulty of the chain, whether it ends the session, the reason in its log for which it refuses a momentum, and whether it blames the peer for it. For one that the peer only passed on, both kinds of nodes say so only in a log of the level `debug`, which `go1` and `rs1` have for this. After that the peer asks for one more thing, to see whether the node still talks to it. If another session has to come before it, for a momentum that was refused already, that one is judged in the same way. An attack that did not get to its point is a finding. So is a momentum or block that a node tells the peer of and that is not on the chain afterwards.

A wrong momentum has one fault, unless its name says that it has two. No node may answer an attack from what it remembers of another one, so each has a momentum hash of its own. The suite looks up which pillars have the next two slots, in a copy of the chain of `rs1`, and signs with their keys. The second one makes a momentum that is right and only comes too early.

**`znnd rollback`**: what both programs print, and the state that they leave.

**Lost slots** (`slots.rs`): after the run, for every slot of the chain, whose it was and whether it has a momentum. Only the slots of a whole net count: from the time on at which all six validators know each other and have the same chain, until one of them is stopped. A slot that had begun before, or is not over when the node is stopped, does not count. The slots after the last momentum do, unless the chain was halted by the unknown spork. It also checks that each momentum was made by the pillar whose slot it was. The suite prints how many slots the pillars of each kind made and lost. In a run from phase 1 on, a kind that made none is a finding: then the count says nothing.

### The phases

| # | What happens |
|---:|---|
| 1 | Six nodes find each other over legacy devp2p. Rules before the sporks |
| 2 | The five upgrade sporks are activated one after the other. During the switch to libp2p, `go3` and `rs3` are down and come back after it, `go2` and `rs2` restart one momentum before it. The rules of `dynamic-plasma` at their exact limits |
| 3 | Every method of all twelve contracts, good calls and refused ones |
| 4 | 27 blocks that break a rule, 240 broken contract calls, broken JSON, batches and pages at their limits, reads of 1,500 unknown addresses |
| 5 | 15 times two spends of the same height, one to a node of each kind at the same moment; the same token twice; a burst of large blocks that moves the plasma price |
| 6 | 187 attacks of a hostile peer, each on `go1` and at the same time on `rs1`: wrong statuses, questions at the limits, payloads that are no payloads, wrong momentums pushed, announced and offered as a longer chain, a side chain, raw bytes on the TCP port |
| 7 | `SIGKILL` of two nodes; a halt of all six and a staggered restart; only `go1` and `rs1` go on; `znnd rollback` by 20 on one node of each kind, which then take the chain again |
| 8 | Two forks, one of the Go nodes and one of the Rust nodes, each with contract receives that the other does not have. The Rust nodes undo at least 12 momentums, then the Go nodes at least 16. One node changes to the longer chain while it runs, two when they start |
| 9 | **The same chain three times:** a net of six Go nodes, one of six Rust nodes and one of three and three continue the chain with the same six producer keys and get the same user blocks. Nobody tells them what to make. All three chains have to be the same to the last byte: who produces when, which contract receives a pillar makes, when it calls `Update()`, which rewards are paid, the order of the blocks in a momentum. It goes over height 300, where the contracts are updated for the first time. Before that, two checks of when a pillar begins to produce: one that is started in its own slot makes the momentum of that slot, and pillars that start from genesis next to a node with the whole chain make their slots in the same tick |
| 10 | Pairs of nodes without any other peer: each kind takes the whole chain from only the other kind, over legacy devp2p and over libp2p, and after a `znnd rollback` by 120 |
| 11 | An unknown spork is activated: all six halt at the same height and refuse to go on when they are started again |

## 5. What May Differ

| Where | Difference | Checked as |
|---|---|---|
| `stats.processInfo` | version and commit | they are those that `znnd version` of the program prints |
| `stats.osInfo` | free memory, goroutines | numbers above 0, and not more memory is free than there is |
| `stats.networkInfo` | the node itself and the order of its peers | the peers are compared as a set, in which nobody is twice, together with the node itself |
| `ledger.subscribe` | each node invents its own ids | the form: `0x` and up to 32 hex digits without a leading zero. The id is the same in the answer and in all texts of the stream |
| Answers that depend on the account pool: `ledger.getUnconfirmedBlocksByAddress`, `getFrontierAccountBlock`, `getAccountBlocksByHeight`, `getAccountBlocksByPage`, `getAccountInfoByAddress`, `getUnreceivedBlocksByAddress`, and `embedded.*` | gossip takes a moment to bring a block to all nodes | asked again at the next momentum only if the nodes did not all have the same waiting blocks, before and after the question. After five momentums it is a finding |
| `stats.syncInfo` | a node learns the height of a peer with the next message of that peer | asked again at the next momentum, up to five times |
| All other questions | | **one try.** Again only if a momentum came while they were asked, also for a raw request and for a block that both nodes refuse |
| `znnd rollback` | the line `consensus:` can say `unchanged` instead of `pruned`: a Rust node removes the data of unfinished periods on every start | only these two words |
| The last line of a node that halts at an unknown spork | a Rust node says "the chain enforces an unimplemented spork, can't continue: " in front of the reason (`UNIMPLEMENTED_SPORK_MSG` in `zenon-protocol`) | the exit code and the whole line, with and without these words |
| Which slots a net loses | a node on a busy machine can be too late | phase 9 starts again when one of its nets lost a slot that the others have, up to three times. It counts these slots for each kind |
| Slots that a pillar lost although the net was whole | the same, in the chain of the validators and in phase 9 | **Expected: 0 for each kind.** One slot that a Rust pillar lost is a finding |
| A momentum **with account blocks** and with two faults, that the peer was asked for: another changes hash, and a producer that does not have the slot | `go-zenon-v1` executes the blocks before it asks who made the momentum, our node does not execute them. `go-zenon-v1` names the changes hash, our node the producer. For an empty momentum both name the changes hash, and for one that was only passed on both name the producer | only for the one attack that is declared to have both faults, and only this pair of texts in this direction. The messages and the end of the session are the same. Each of the two faults alone has attacks of its own, with one reason for both nodes |
| A momentum with a wrong hash or signature, or with a producer that does not have the slot, and in it a contract receive that `go-zenon-v1` can't generate itself | our node quarantines the peer that delivered it, `go-zenon-v1` nobody ([test ledger](TEST_MIGRATION_LEDGER.md), section 35.2). An honest peer has no such momentum | not part of the suite. For our node there is a test; what `go-zenon-v1` does is from reading its source |
| The question for a longer chain in a session with a hostile peer | a peer that delivers a momentum it was asked for has shown a longer chain with it. The node looks around for such peers every 250 ms. If that comes before the momentum is refused, it asks this peer | exactly this one question may be there or not, only in the attacks that name it (`Race::Question`) |
| The status of a node that refuses the status of the peer | both are sent at the same time, and the end of the session can be first | the status may be missing only in the attacks that name it (`Race::Status`) |
| What a node tells the hostile peer by itself | new momentums and account blocks of the live chain | left out of the comparison of the two nodes, but each of them has to be on the chain afterwards |
| A log | the two kinds of nodes have other words for refusing a peer | the attacks compare the hash and the reason, which are the same word for word. For a momentum that was refused before our node says "side-chain momentum was already rejected". Of one that was passed on it logs only the first eight digits of the hash. That one is early, or does not lie on the head, are no verdicts, and each kind of node has a text of its own for them |

The attacks are made for the head of the chain. If a momentum comes while they run, they are made and run again whatever the nodes did. The suite prints how often that was, how often one of the two races went the other way, and which questions were asked again.

Apart from that the logs are not compared, only searched for panics.

## 6. Changes of `go-zenon` That the Suite Repeats

The suite started as a test of the port of `go-zenon`. All 249 pull requests of `zenon-network/go-zenon` up to #357 were audited then, and these have a case of their own. What is right is what `go-zenon-v1` does:

| Area | Upstream `go-zenon` PRs Tested |
|---|---|
| Sporks & P2P cutover | `#121` (`P2PBackend: "libp2p"` cold join), `#280`, `#333` (S-7/S-7b ack recency), `#288` (`EpochRewardTermsSpork`) |
| Dynamic Plasma & PoW | `#174` (`Plasma.SetVariables`), `#179` (pre/post-DP receive-with-data), `#346` (exact PoW target boundary) |
| Verifier & Embedded | `#67`, `#162` (invalid Ed25519 PTLC points), `#182`, `#210` (`SetTokenTuple` > 100%), `#216` (PTLC reclaim lock), `#223` (>16 KiB call data), `#248`, `#327` (embedded sender RPC gate), `#347` (Bridge `ChangeTssECDSAPubKey`) |
| ABI Decoding & Re-pack | `#185`, `#205`, `#255`, `#273`, `#336`, `#338`, `#339` (non-canonical left-padding) |
| JSON-RPC & WS | `#89` (batch limit), `#146` (WebSocket parity), `#180`, `#189`, `#190` (`null` descendant), `#215`, `#219`, `#250`, `#251` (oversized amount) |
| P2P Wire & Downloader | `#83`, `#84`, `#129`, `#141`, `#154`, `#175`, `#244`, `#252`, **`#350`** (bad Ed25519 pubkey momentum classification) |
| Account Pool Memory | **`#351`, `#355`, `#357`** (read-miss `AccountManager` allocation DoS) |

## 7. Results

### `go-zenon-v1` `0839de28` (`dev` with pull request #239), 2026-12-29

The whole suite as it is described here, seed `2390`, `zenon-rs` `2673ed99`, 87 minutes on one Mac (arm64): all eleven phases, **no finding**.

- 107,651 questions in 20 comparisons: none answered differently, and none put again.
- 13 comparisons of the whole state, the largest with 6,438 entries: all equal.
- 241 texts on 11 WebSocket streams of six nodes: no stream differs.
- 187 attacks of a hostile peer: both nodes do what `go-zenon-v1` does, and for the same reason. Only for the momentum with a block and two faults `zenon-rs` names the other one ([section 5](#5-what-may-differ)).
- 27 of 27 blocks that break a rule are refused with the same text. Of 240 broken contract calls both kinds refuse 224 and accept 16. 15 of 15 races between two spends end with one winner on all six nodes.
- `rs1` undid 18 momentums while it ran, and then `go1` 18.
- Six Go, six Rust and three and three pillars make the same chain from height 292 to 314, with the first five `Update()` calls at 301.
- Each kind takes the whole chain from only the other kind, over legacy devp2p, over libp2p, and after a rollback by 120.
- Slots of the whole net: Go made 145 and lost none, Rust made 134 and lost none.
- All six halt at height 356 with exit code 2, before the unknown spork at 357, also when they are started again.

### `go-zenon-v1` `5bc3368`, 2026-12-28

The whole suite before pull request #239, with 171 attacks, seed `1618`, `zenon-rs` `b9824c34`, 81 minutes on one Mac (arm64): all eleven phases, **no finding**. The node of `b9824c34` is the one that came into `dev` with PR #57: the later commits of that PR changed only the suite.

- 106,484 questions in 20 comparisons: none answered differently, and none put again.
- 13 comparisons of the whole state, the largest with 9,246 entries: all equal.
- 243 texts on 11 WebSocket streams of six nodes: no stream differs.
- 171 attacks of a hostile peer: both nodes do what `go-zenon-v1` does, and for the same reason. Only for the momentum with a block and two faults `zenon-rs` names the other one ([section 5](#5-what-may-differ)).
- 27 of 27 blocks that break a rule are refused with the same text. Of 240 broken contract calls both kinds refuse 222 and accept 18. 15 of 15 races between two spends end with one winner on all six nodes.
- `rs1` undid 12 momentums while it ran, and then `go1` 18.
- Six Go, six Rust and three and three pillars make the same chain from height 292 to 314, with the first five `Update()` calls at 301.
- Each kind takes the whole chain from only the other kind, over legacy devp2p, over libp2p, and after a rollback by 120.
- Slots of the whole net: Go made 123 and lost none, Rust made 121 and lost none.
- All six halt at height 315 with exit code 2, before the unknown spork at 316, also when they are started again.

Two seeds had run before with the same attacks and comparisons, all eleven phases, **no finding**. After them only waiting times and small checks of the suite changed. Seed `31415` ran with the same node. That of seed `4242` was an older one, without PR #55 (a panic stops the node) and PR #56 (faster sync, less memory).

| | Seed `31415` | Seed `4242` |
|---|---:|---:|
| `zenon-rs` | `b9824c34` | `86563617` |
| Minutes | 79 | 82 |
| Questions in 20 comparisons, answered differently | 107,168, 0 | 107,597, 0 |
| Comparisons of the whole state, different | 13, 0 | 13, 0 |
| Entries in the largest state | 9,815 | 9,756 |
| WebSocket texts, streams that differ | 241, 0 | 241, 0 |
| Attacks of a hostile peer | 171 | 171 |
| Broken contract calls: both refuse, both accept | 221, 19 | 220, 20 |
| Momentums that `rs1` and then `go1` undid while they ran | 12, 18 | 12, 20 |
| Slots of the whole net: Go made and lost | 124, 0 | 121, 0 |
| Slots of the whole net: Rust made and lost | 116, 0 | 122, 0 |

The attacks alone (`--hostile-peer-only ""`) also ran on the chains of the seeds `7` and `2026`, with the same result: 171 attacks each, **no finding**.

**With the suite of `240d4268`,** in which the empty momentums with two faults could still differ, two seeds had run before, all eleven phases, **no finding**:

| | Seed `1337` | Seed `2718` |
|---|---:|---:|
| `zenon-rs` | `0995f310` | a merge of `0995f310` and `8a845159` |
| Minutes | 81 | 78 |
| Questions in 20 comparisons, answered differently | 106,855, 0 | 106,396, 0 |
| Comparisons of the whole state, different | 13, 0 | 13, 0 |
| Attacks of a hostile peer | 170 | 170 |
| Momentums that `rs1` and then `go1` undid while they ran | 12, 17 | 15, 16 |
| Slots of the whole net: Go made and lost | 124, 0 | 123, 0 |
| Slots of the whole net: Rust made and lost | 122, 0 | 117, 0 |

A run before these two, with seed `1337` as well, had one finding: a slot that `rs3` had lost. It was an error of the count. The slot had begun 0.4 s before the net was whole, and `rs3` had made its momentum on the fork that it then gave up. Such a slot does not count any more (`e8d17bbe`).

**With the suite of `d2eec969`,** which was less strict ([test ledger](TEST_MIGRATION_LEDGER.md), section 35.1), three seeds had run before, all eleven phases, **no finding**:

| | Seed `1337` | Seed `7` | Seed `2026` |
|---|---:|---:|---:|
| `zenon-rs` | `92e1e5fd` | `1c152239` | `1c152239` |
| Minutes | 78 | 79 | 78 |
| Questions in 20 comparisons, answered differently | 105,797, 0 | 105,973, 0 | 105,884, 0 |
| Comparisons of the whole state, different | 13, 0 | 13, 0 | 13, 0 |
| Entries in the largest state | 8,903 | 9,652 | 9,433 |
| WebSocket texts, streams that differ | 237, 0 | 230, 0 | 237, 0 |
| Broken contract calls: both refuse, both accept | 222, 18 | 221, 19 | 223, 17 |
| Momentums that `rs1` and then `go1` undid while they ran | 17, 18 | 15, 20 | 16, 20 |
| Slots of the whole net: Go made and lost | 110, 0 | 102, 0 | 106, 0 |
| Slots of the whole net: Rust made and lost | 100, 0 | 101, 0 | 101, 0 |

The same in all three:

- 27 of 27 blocks that break a rule are refused with the same text, and 15 of 15 races between two spends end with one winner on all six nodes.
- 138 sessions of a hostile peer go the same way with a Go and a Rust node.
- Six Go, six Rust and three and three pillars make the same chain from height 292 to 314, with the first five `Update()` calls at 301.
- Each kind takes the whole chain from only the other kind, over legacy devp2p, over libp2p, and after a rollback by 120.
- All six halt at the same height at the unknown spork with exit code 2, also when they are started again.

**What the suite found.** The blocks, the state and the answers were never different. Two other things were, and both are fixed.

An empty momentum with two faults, another changes hash and a producer that does not have the slot, was refused for the changes hash by a Go node and for the producer by a Rust node. So a Rust node held it against another peer, did not remember it, and rolled its chain back again each time a side chain with it came (`6e08c2f0`, section 35.2 of the [test ledger](TEST_MIGRATION_LEDGER.md)).

And a Rust pillar left some of its own slots empty where a Go pillar makes them. The old column is `1e18e8f3`, before the fix in section 38 of the [test ledger](TEST_MIGRATION_LEDGER.md):

| | Go | Rust before | Rust now |
|---|---|---|---|
| Started in its own slot, three times in each run | makes the slot each time | 1 of 3 | 3 of 3 |
| Started about 300 momentums behind the chain, the next 6 slots | makes 5 or 6 of them | 1, where Go made 6 | the same ones as Go |
| Alone in its net, while the clock is set back by 5 ms every 20 s | 10 of 10 | 6 of 10 | 10 of 10 |
| Phases 1 and 2 with this clock, slots of the whole net | none lost | 18 made, 2 lost | 20 made, none lost |

"Now" is `92e1e5fd` in the third row and `1c152239` in the last one. These two rows used a small library that gives the nodes such a clock; it is not part of the repository. With the clock of the machine as it was, the old node lost none of 447 slots in 75 minutes.

**go-zenon-v1's own suite**, two nodes each of `go-zenon` `175f3056`, `go-zenon-v1` `5bc3368` and `zenon-rs` `1c152239` (seed `1337`, 120 rounds of broken calls, 8 races, 53 minutes): all ten phases, **no finding**. The nodes made 84, 86 and 88 momentums. `rs1` was killed with `SIGKILL` and came back. The island with both Rust nodes gave way in the first fork and won the second one. All six halted at 266, before the unknown spork at 267. Its hostile peer, its cold sync and its comparison of refusals use only the Go nodes, so for these our suite is the only judge.

### History: Runs Against `go-zenon` `175f3056`

The runs below are from before `go-zenon-v1` was the reference. The suite had ten phases, compared a choice of fields, and accepted different refusal texts. Its phases 8, 9 and 10 are 8, 10 and 11 today.

#### Phase 8 Release-Gate Runs With `zenon-rs` v2 (`--seed 1337`, 2026-12-05)

Full tables and numbers are in [`docs/BASELINE_MANIFEST.md`](BASELINE_MANIFEST.md) §8.4. Two harnesses were run with the final release v2 `znnd`:

- **This harness, 3 `go-zenon/dev` + 3 `zenon-rs` v2:** Phases 1–7, 9 and 10 passed. Phase 8A built true competing forks, and on healing all three Rust nodes rolled back their 7-momentum fork onto the Go chain; the harness's own waits then timed out on the Go island (election schedule, go-libp2p re-peering), so 8B ran only in the second harness. Phase 6 recorded two `MEDIUM` coverage findings that apply to `go1` and `rs1` alike (the rogue P2P-A peer is cut off before either node requests its bad-pubkey blocks).
- **go-zenon-v1's harness in 3-way mode, 2 `go-zenon/dev` + 2 `go-zenon-v1` + 2 `zenon-rs` v2** (`cmd/mixed-testnet-fuzzer --ref-znnd … --v1-znnd … --rs-znnd …` in the go-zenon-v1 repository): Phases 1–4 and 6–9 passed, including both 3v3 reorg directions with the Rust nodes on either island and `rs1` `SIGKILL`ed. Phase 5 could not finish because of that harness's 45 s "next height" waits (empty slots of the unrun 7th pillar plus a go-zenon producer that skipped its own slot). Phase 10 recorded a `CRITICAL` finding: one of its 250 ms polls saw `rs1`'s rejected momentum at the unknown-spork enforcement height before it was rolled back. That momentum was never committed, and the open fix is tracked in `BASELINE_MANIFEST.md` §8.4.
- **Across all phases of both harnesses:** `0` chain splits and `0` state divergences.

**Harness fixes in Phase 8 Wave B2:**

1. `wait_contract_settle` waits until the send's paired contract receive is confirmed on both nodes. A go-zenon producer creates embedded autoreceives only after its own momentum, and a node that receives such a block before the momentum it acknowledges drops it and creates it again one slot later. The old `conf_h + 1` assumption made a Phase 3 Token transfer run before its Mint had paid out.
2. `--start-phase N` waits until every node passes the highest frontier seen at restart before comparing chains, as go-zenon-v1's harness does. Without that, a run interrupted mid-partition always resumed into the partition's own forks.

#### Full 10-Phase Baseline Run (`--seed 1337`, `zenon-rs` v1 @ `64eb6a7` vs `go-zenon` @ `175f305`)

> These numbers are from the v1 port (before the v2 re-architecture, when `zenon-rs` still used `fjall` storage and `rust-libp2p`). They are kept as the historical baseline; the v2 release-gate runs are summarised above.

- **Consensus splits / state divergences / panics:** **`0`** across **`420`** mixed momentums (`Go = 202`, `Rust = 209`).
- **Spork activations:** All 5 upgrade sporks activated live cleanly (including DevP2P -> libp2p transport cutover at `h = 20` and Dynamic Plasma `v1 -> v2` cutover at `h = 29 -> 30`).
- **Embedded contracts:** `12 / 12` passed with full Go/Rust state & WebSocket parity.
- **Verifier & ABI fuzzing:** `27 / 27` verifier adversarial cases and `240 / 240` deterministic ABI mutations (`222` both-rejected, `18` both-accepted) matched Go/Rust `100%`.
- **Chaos & congestion:** `15 / 15` simultaneous Go-vs-Rust double-spend races converged on the exact same winner across all 6 nodes; 72-block congestion burst pushed `nextFusionPrice` to `1100` with `0` splits.
- **Bidirectional 3v3 competing fork reorgs:**
  - `8A` (Go-longer): True competing fork at `h = 386`; all 3 `zenon-rs` nodes rolled back cleanly and converged onto Go at `h = 393` (`go_tx = true`, `rs_tx = false`).
  - `8B` (Rust-longer): True competing fork at `h = 395`; all 3 `go-zenon` nodes rolled back cleanly and converged onto `zenon-rs` at `h = 402` (`go_tx = false`, `rs_tx = true`).
- **Cold cross-implementation sync:** Both `rs-cold <- go1` and `go-cold <- rs1` synced `1..412` bit-for-bit.
- **Unknown spork emergency halt:** All 6 validators halted identically at `h = 420` (`enforcementHeight = 421`) and refused to advance on restart.

#### Issues Discovered & Fixed (v1)

Zero consensus bugs were found. Two non-consensus DoS/hygiene gaps matching post-`175f305` upstream `go-zenon` PRs were identified, filed, and fixed. The file, type and function names below are the v1 ones at the time of the fix; both fixes carry over to v2 as tracked regressions (`RS-01`, `RS-02` in [`docs/BUG_CATALOG.md`](BUG_CATALOG.md)):

1. **Issue [#1](https://github.com/0x3639/zenon-rs/issues/1) -> Fixed in PR [#3](https://github.com/0x3639/zenon-rs/pull/3)** *(ports upstream `go-zenon` PR #350)*:
   - `crates/zenon-vm/src/verifier/momentum.rs::momentum_static` mapped `verify_signature` errors (non-32-byte Ed25519 public keys) to `VerifierError::Internal` instead of `VerifierError::MSignatureInvalid`, bypassing downloader `rejectedCandidates` memory and peer quarantine.
   - Confirmed live in Phase 6 (`bad-pubkey-reoffer peer-drop=false` prior to fix).
2. **Issue [#2](https://github.com/0x3639/zenon-rs/issues/2) -> Fixed in PR [#4](https://github.com/0x3639/zenon-rs/pull/4)** *(ports upstream `go-zenon` PRs #351, #355, #357)*:
   - Read-only `AccountPoolImpl` paths (`get_patch`, `get_account_store`, `get_frontier_account_store`, `get_uncommitted_account_blocks_by_address`) called `get_account_manager_locked`, opening stable account DB snapshots and inserting empty `AccountManager` entries into `AccountPoolInner.managers` for every unseen-address read miss.
   - Confirmed via code audit and Phase 4D RSS probe (`+5.5 MiB` across 1,500 random unseen addresses prior to fix).

#### Post-Fix Live Verification (PR #3 + PR #4 Combined, v1)

Rebuilding `znnd` with both PR [#3](https://github.com/0x3639/zenon-rs/pull/3) and PR [#4](https://github.com/0x3639/zenon-rs/pull/4) applied and re-running Phases 1–2, Phase 4 (`accountPool` probe), and Phase 6 (rogue libp2p attacker) on a fresh 6-node mixed cluster confirmed **`0` total findings**:

- **Phase 6 (`PR #350` wire quarantine):** `Rogue libp2p peer -> rs1: bad-pubkey-reoffer peer-drop=true` (matching `go1: bad-pubkey-reoffer peer-drop=true`), confirming `zenon-rs` immediately classifies bad-length Ed25519 pubkey momentums as `VerifierError::MSignatureInvalid` (`ErrDataInvalid`) and drops/quarantines the rogue peer.
- **Phase 4 (`PR #351/#355/#357`):** `27/27` verifier adversarial cases, `36/36` ABI mutation rounds, and `1,500 × 3` unseen-address `accountPool` queries passed with `0` findings (`0` pooled manager allocations verified by `account_pool_read_paths_do_not_allocate_manager_on_miss`).
