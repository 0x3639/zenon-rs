# `execdiff` — execution differential against go-zenon-v1

Runs one chain on two complete nodes, go-zenon-v1 and zenon-rs, and compares everything a momentum
commits to. The reference is go-zenon-v1 at commit `0839de2870e157d746a6509043364d756d202451`
(`build.sh` pins it). There is no copy of go-zenon-v1 in this repository.

## What a run proves

A Go driver writes the user blocks. One node (`-producer go` or `rust`) makes every momentum with its
real pillar worker, and the other node imports it, so the importer executes every contract receive
again. A run agrees only if

- the importer accepts every momentum: same contract receives, sends, data, plasma and prices, same
  `ChangesHash` of every block and momentum;
- the complete state (every key and value) is the same at the end, and every N momentums with
  `-dump-every N`;
- with `-gossip`, both nodes give the same accept or refuse verdict on every user block, as one from RPC
  and, if that is refused, as one from a peer, and both pools have the same last block of every account
  and as many blocks of it, before and after every momentum;
- with `-forge P`, both nodes give the same verdict on altered copies of P percent of the momentums,
  and still accept the genuine momentum after refusing them;
- with `-rivals P`, both nodes give the same verdict on a second block of the same height and choose the same
  one of the two;
- with `-mode sync`, both nodes take the same batches of momentums, change to another branch at the same
  time, and have the same frontier, pools and complete state after every batch;
- with `-rollbacks 1,100`, both nodes do the same when their chain is taken back by 1 and by 100
  momentums at the end of the run, as by `znnd rollback`, have the same state then, import the momentums
  again, and have the same state as before.

The last line says how much was compared: `dumps` complete states (the first is the genesis), `verdicts` on
user blocks, `rivals`, `forged` momentums, `batches`, `reorgs` with the most momentums that one replaced
(`deepest`), and `rollbacks`. A run that was asked for one of these and compared none ends with
exit code 2, and so does one without a momentum, or without one made under its `-live` spork. A flag that
the chosen mode ignores and a value that makes no sense are refused in the same way; `driver/flags.go`
has one rule for every flag. `peer-only` counts the user blocks that both nodes took only as from a peer.

It does not prove that both nodes refuse for the same reason. The reasons of forged momentums are
counted per pair in `stats.json` (`forged`) and those of reverted calls in `reasons`. Only where the reason
is all that a refusal says it is compared: a full pool in `-mode limits`, and some
[batches](#batches-and-branches).

Not covered: the network, the part of a sync that finds and downloads momentums, RPC, the wallet, and
mainnet history. What reorgs leave out is [below](#batches-and-branches).

The state is in memory, except with `-rollbacks`, and time and random numbers come from the driver, so equal flags give an equal
chain, whichever node produces, except with `-secs N`, which ends a random chain after N seconds of real
time. To look at such a chain again, use the archived one (`-mode replay`).

## Build and run

```sh
./build.sh /path/to/go-zenon-v1        # any checkout that contains the pinned commit; only read
./run.sh try -mode boundary -sporks A2,B2,H2,P2
./batch.py                             # the standard set, about 10 minutes with 4 jobs
./batch.py --known                     # the chains on which zenon-rs once differed
./selftest.py                          # breaks the answers of the Rust node: no run may say AGREE then
./mutate.py                            # changes the Go code in 36 places: 34 must be noticed, 2 change nothing here;
                                       # and pool and sync of zenon-rs in 15 ways, which must all be noticed
```

Everything is written to `target/execdiff` (or `$EXECDIFF_WORK`), a run to `runs/<name>` there. Two runs
with one name cannot run at the same time: the second ends with exit code 2. `JOBS` limits the build. Go
fetches its toolchain and modules as usual; with `GOPROXY=off` they have to be in the module cache.

Ctrl-C or SIGTERM ends a script and all nodes it has started, with exit code 2 (`vectors.sh`: 130 or
143). No temporary folder is left.

`EXECDIFF_RSNODE=<binary>` runs the same chains with another build of `rsnode`, for example one of
another branch.

| Exit code of `run.sh` and `batch.py` | Meaning |
| --- | --- |
| 0 | the nodes agree |
| 3 | the nodes disagree; the last line says where |
| 2 | the harness itself failed, so the run says nothing. A node whose process ends or hangs also counts here and not as a node that refuses; the last line names the block or momentum it was given |

A run that disagrees keeps its chain (not with `-mode sync` and `-mode limits`, see below). This imports it
again:

```sh
./run.sh <same name> -mode replay
```

It has the exit codes above: 0 if both nodes accept every momentum and have the same state after the last
one, 3 if one node refuses a momentum or the states differ, and 2 if both refuse one. If they do not agree
it also prints, for this momentum (the last one if the states differ), the blocks that differ: generated
block, revert reason and changed keys of both sides. User blocks outside the momentums and forged
momentums are not kept, so a replay can agree after a run that found a difference in one of them.

### Flags

| Flag | Meaning |
| --- | --- |
| `-mode boundary` | scripted chain at the limits of every contract method: amounts, times, counts, overflows |
| `-mode scenario` | scripted chain with one normal life cycle of every contract |
| `-mode random -n 400 -seed S` | random calls to all contracts; `-focus bridge\|rewards\|govern` weights a few of them |
| `-mode pow` | user blocks that pay with PoW, or with PoW and fused plasma, while the work price moves |
| `-mode pool` | user blocks that the pools drop, at a spork and after 360 momentums, also when one that pays as little has taken the place of the first; needs `-gossip`, spork `D` and a later one before momentum 40 |
| `-mode sync -n 20 -rounds 12 -seed S` | batches of momentums and branches, see below; `-n` is the length of the first chain and `-rounds` the number of branches after it; also takes `-ops`, `-focus`, `-pow`, `-live`, `-rivals` and `-limits` |
| `-mode limits` | an account with as many waiting blocks as a pool takes, of which a momentum takes two, and two accounts of which a waiting block is replaced |
| `-limits 5,6,20,12` | in `sync` and `limits` mode, small pools: blocks of an account, accounts, blocks in all, and the momentums that a block may wait (`limits` mode needs at least 3 blocks of an account, 3 accounts, 3 blocks more in all than of an account, and 4 momentums). Without it they are those of a real node (500, 16,384, 65,536 and 360) |
| `-mode known -case C` | the smallest chain for a difference zenon-rs once had, see below |
| `-pow P` | in `random` and `sync` mode, P percent of the user blocks pay with PoW or with PoW and fused plasma |
| `-gossip` | also offer the user blocks to the node that imports, see below |
| `-rivals P` | in `random` mode with `-gossip`, and in `sync` mode, P percent of the user blocks get a competing block of the same height, see below |
| `-forge P` | offer altered copies of P percent of the momentums to both nodes (Go producer), see below |
| `-forge-end H` | from this height a forgery that both nodes accept ends the run, see below |
| `-forge-kinds RE` | only the forgeries whose name matches; `driver/forge.go` lists them. Without it all but `unhashed-*` and `stale-*` |
| `-foreign RE` | the Go producer itself makes momentums with the forgeries whose name matches, see below |
| `-rollbacks 1,100` | at the end, roll both nodes back by each of these numbers of momentums and import them again. Whether consensus points were deleted is not compared: go-zenon-v1 stores those of a period when somebody asks, zenon-rs when the period is over |
| `-sporks A2,D80` | a spork letter and the height from which it is active |
| `-live D` | contract calls activate this spork while the chain runs; the genesis lists it as not activated. In `random` chains this is left to chance; `scenario` cannot do it with `B` |
| `-timeout 5m` | how long a node may take for one answer before the run ends with exit code 2; `batch.py --timeout` limits a whole chain |
| `-profile mainnet` | mainnet delays and epoch length instead of short ones |

Spork letters: `A` Accelerator, `H` HTLC, `P` PTLC, `B` BridgeAndLiquidity, `L` Libp2p,
`D` DynamicPlasma, `R` embedded refund, `E` epoch reward terms.

### User blocks

Without `-gossip` only the producer gets the user blocks, and the importer sees those that enter a
momentum. With it both nodes judge each of them, except the blocks of the pillars' own accounts.

The pool has two price rules. From RPC it takes a block only at the prices of the last momentum; from a
peer, who may not have that momentum yet, also at the prices of the momentum before it. A pool takes a
block once, so the driver offers it as from RPC first, and as from a peer only if both nodes refuse that.
zenon-rs then screens it before it checks anything else, as it does with gossip, and go-zenon-v1 checks it
in full: a screen that refuses what a peer may send makes the verdicts differ.
The second rule decides something only after the price has risen: `-mode pow` pays exactly the old price
and one plasma less then, and with `-pow` random payments fall between the two prices now and then. If
such a block was made and no node took it, the run ends with exit code 2.

A block that pays too little for the current price waits in the pool. With DynamicPlasma both pools drop
it when another spork comes into force, because it acknowledges an older momentum, and when it has waited
for 360 momentums. The driver therefore asks both nodes for the last block of an account, waiting ones
included, before it sends the next one, and for those of all accounts before and after every momentum. The
hash of the last block covers all blocks before it, and the number of blocks in the pool shows whether one
is still there that a momentum has. A difference ends the run with exit code 3.

Not compared are the accounts of the pillars and of the contracts, whose waiting blocks only the producer
has. In `sync` and `limits` mode neither node makes blocks, and the contracts are compared, too.
Without `-gossip` no pool is compared, and a block that the producer loses is not noticed.

### Competing blocks

Of two blocks of one account and height a pool keeps the one that pays the better price, or at the same price
the one with the smaller hash, whichever came first.
With `-rivals P` a user block gets a second one now and then: at the height of any block that waits, so that
those behind it lose their place, or of one of the last two in momentums. It has another amount, receiver,
acknowledged momentum or plasma, or only one byte more of data. One in five is no new block but one that was
offered before, also one that has been replaced or whose previous block has.

Sometimes each node gets another one of two such blocks. Then either the next momentum decides, and the
other node has to give up its own, or each gets the block of the other one, too, and both have to end with
the same. In `sync` mode they are always exchanged before the next batch.

If the next momentum takes neither, the nodes exchange them after it. If they are the first blocks that wait,
the nodes may count the age of the account from different momentums then, which is no fault. So both get a
third block, which pays more than the two and what a new block has to pay. With it the age begins again in
both. Behind another waiting block the age is that of the first one, and nothing more is needed. After that
the account is compared like any other. `apart` in `stats.json` counts how these cases ended.

### Limits of the pools

`-mode limits` sends blocks of one account until both pools refuse one more, lets a momentum take the first
two, and waits until the rest is too old. With DynamicPlasma both pools drop it 360 momentums after the one
that took the others; without, they keep it. Two chains of the standard set do so with the real limits.

In the meantime a block of two other accounts is replaced by one that pays the same. If it is the first that
waits, the age of the account begins again. If it is the second one, it does not.

The plasma that an account can fuse pays for exactly 500 transfers. The blocks therefore pay a small part
with PoW, so that there is enough for the one that is too many. Both nodes have to say that the pool is full,
as from RPC and as from a peer; any other reason ends the run.

The other limits of a real node would take 16,384 accounts or 65,536 blocks. `-limits` gives both nodes small
ones, through fields that `AccountPoolConfig` of go-zenon-v1 and `ProtocolParams` of zenon-rs have anyway. A
full pool drops the accounts that have been in it for the longest time, with all their blocks. With small pools
the last blocks of all accounts are therefore compared after every new user block in `sync` mode.

### Batches and branches

A third node, the maker, makes the momentums of `-mode sync`. It is a go-zenon-v1 node that only the driver
talks to. It goes back with `MomentumPool.RollbackTo` and makes another branch from there: with other user
blocks, some of those of the first branch, or older ones, with contract receives, and with `-live` sometimes
with a new spork.

The two nodes that are compared make nothing. They get the momentums in batches through the function that a
sync of each node calls with what it has downloaded: `ApplyAttributedBatchPreverified` of go-zenon-v1 and
`insert_preverified_chain` of zenon-rs. The batches are

- a part of a branch, or all of it, 1 to 444 momentums in the standard set;
- with known momentums before the new ones, without the first ones, with one missing, or with known ones only;
- up to 30 seconds too early;
- with a forged momentum in the first, a middle or the last place, and those behind it sealed again;
- one that was rejected before, with something before it or without its end;
- at the end of a run, two momentums with a timestamp that no clock will ever show, up to the last one of 64
  bits, on the frontier and beside it, by each pillar. Only the one that has the slot is excused.

A branch leaves the chain up to 32 momentums below its end, and is shorter, as long or longer. Both nodes
replace no more than 30 momentums (`LegacyMaxReorgDepth`), and only for a longer branch that comes in one batch.
Some rounds go back to the end of an earlier branch. Between the batches both nodes get user blocks: those of
the branch that is offered next, of another one, and new ones, of which the maker gets none, the first ones or
all.

After every batch the driver compares the verdict, the momentum it names and the peer it blames, the
frontier, the pools and the complete state. A batch is

- `rejected` if a momentum of it is held against a peer, whom the sync then puts into quarantine. zenon-rs
  can also blame a peer without that. `rsnode` calls it `dropped`, which go-zenon-v1 never says, so the nodes
  differ then;
- `refused` if it is held against nobody. Here the reasons have to be the same, in the words of each node
  (`sameReason` in `driver/sync.go`);
- `deferred` if one of its momentums has to wait. The momentum is compared, but not the reason, because
  go-zenon-v1 gives none;
- `taken`, `already canonical`, `not longer`, `misplaced` or an `unknown spork`.

The reasons of both nodes are counted in `stats.json` (`batches`), and `batch.py` ends with those pairs that
are not the same.

Not covered:

- the downloader and the staging of a branch before it is offered, and what a node does with a peer that it
  blames;
- a node that makes momentums itself after a reorg;
- user blocks that arrive during a reorg, and a reorg while the pools of the nodes differ;
- stores on disk over a reorg: the state is in memory;
- a batch that is `deferred`: none of the chains makes one;
- the pool of threads that checks signatures ahead of a sync, and its keys over several batches: the driver
  checks each batch by itself;
- who listens to the pool, and what sends waiting blocks to the peers again;
- a spork that the node does not know, in a branch;
- contract blocks that no node makes, in a branch. After them the nodes differ on purpose, see below;
- `-mode replay`. If a batch makes the nodes differ, `stats.json` has it (`extra`), and the flags make the
  same run again. `-v` prints every batch.

### Forged momentums

A forgery is a real momentum with one change: a block is left out, repeated, moved or altered, a header
field differs, or bytes that no hash covers. The driver gives it the prices and the `ChangesHash` that Go
computes for the new content and seals it with the key of its pillar, so the change itself has to be
noticed. Go judges it without a commit.

Both nodes get every momentum with the time of its arrival, normally its slot. A node refuses a
timestamp that is more than 10 seconds ahead of its clock, so `early-10s` and `early-11s` offer the
genuine momentum that much too early, and `next-slot-10s` and `next-slot-11s` a momentum of the next
elected pillar. The first of each pair is valid. The genuine momentum has to be accepted in its slot
after it was refused as too early.

Some forgeries are valid momentums. If Rust accepts one it is on another chain, and the run cannot go on.
The driver therefore keeps them back (`not-offered` in the last line) until the chain is long enough: a
random height in the second half of a random chain, or the one given with `-forge-end`. From there the
first one is offered to Rust too, after a comparison of the complete state at this height, and the last
line says `ENDED EARLY`. A script has no known length, so without `-forge-end` its chain always runs to
the end.

This is weaker than it looks. Rust checks many things twice, before and during execution, and equal
verdicts do not show that the first check works. Six content checks were removed from Rust one at a time:

- the price comparison (`fusion-price`) and the price floor (`user-cheap`, only with `-mode pow`, where
  the work price rises) change a verdict and are noticed;
- a send that no receive emits, gaps in an account chain and stale acknowledgements are refused later
  anyway, so only the reason changes;
- the rule not to remember a verdict on a tampered body has no effect here, because Rust remembers all
  served bytes and the genuine momentum has other bytes. Unit tests in `zenon-protocol` cover it.

### Contract blocks that no node makes

The hash of a contract receive covers what each of its sends claims to have as its hash, and nothing else
of the sends. Below the height of the contract receive rules (75 here) a momentum may therefore hold a
receive whose plasma fields are not zero, and sends with any other value in nearly every field: key,
signature, `ChangesHash`, amount, address, type, previous block, even another height. Only the version, the
chain identifier and the acknowledged momentum have to be right. No node makes such blocks, but every node
has to store them as they came: they are part of the `ChangesHash`. A send can take the height of another
block that way, name a user as its sender, or claim to receive a block itself, also one that waits for a user
or for another contract.

The kinds `unhashed-*` and `stale-*` are these. `-forge` offers them only if `-forge-kinds` names them. With
`-foreign '^(unhashed|stale)-'` the Go producer puts them into its own momentums wherever go-zenon-v1 accepts
them, so that both nodes go on from there: they receive the sends, and compare the complete state at the
end. The last line counts the changes (`foreign`).

`-foreign` alone does not notice if Rust accepts more than Go, because what Go refuses never gets into a
momentum. The generated `foreign-*` chains therefore have
`-forge 100 -forge-kinds '^(unhashed|stale)-' -forge-end 1000000` as well: that compares the verdict on each
such momentum that Go refuses, and keeps back those that it accepts.

With `-rollbacks` as well, the nodes can differ after a rollback. If a send took the height of a block of an
older momentum, zenon-rs has the older block again when that momentum is gone, as a node that never had the
momentum does. go-zenon-v1 leaves the height empty: it records the undoing of a momentum without looking for
a block that is there already (`IsNomKnownNewKey` in `internal/storage/hotcache.go`), and later it may refuse a
momentum that it had before ("previous block is missing"). A chain on which only blocks of the same momentum
lose their place agrees; `rollback-foreign-*` are such chains.

### Known cases

A case is a chain with the fewest calls that reach a difference once recorded between the two nodes.
zenon-rs has the fixes, so the nodes have to agree on all of them; `edge` and `1.7` never differed.
`./batch.py --known` runs them, together with the random seeds 1095 and 1148, which met case `1.2a` by
themselves (as does `random-1009-rust` of the standard set), and 91007 with `-pow` and `-gossip`, where the
pool of zenon-rs took a block below the price floor before it had go-zenon-v1 #146.

| Case | Subject | Sporks |
| --- | --- | --- |
| `1.1` | `RemoveTokenPair` with the zero token standard | with `D2` |
| `1.2a`, `1.2b` | the token pair changes between `UnwrapToken` and `Redeem` | with `D2` |
| `1.3` | bridge signature with trailing bytes, received after the spork | with `D80` |
| `edge` | calls that the spork changes, received by the momentum that activates it | with `D80` |
| `1.5` | the work price passes 2^63 | with `D2` |
| `1.7` | genesis with an empty legacy pillar entry (both nodes refuse it) | any |
| `1.8` | time challenge whose end does not fit into 64 bits (needs a delay near 2^64, which no network uses) | without `D` |

## The chains in the repository

`testdata/execution_chains/` holds five chains that the unchanged reference code made.
`crates/zenon-node/tests/v1_execution_chains.rs` imports them without Go and compares accept or refuse,
every `ChangesHash` and the SHA3-256 of the final state. Four chains call every contract method;
`foreign_contract_blocks` is a short one made with `-foreign`.
`scripts/mutations/v1_execution.json` lists changes to the Rust contracts that these tests catch.

```sh
./vectors.sh            # write them again
./vectors.sh --check    # generate them in a temporary directory and compare
```

A `.chain` file is a list of records: one byte kind (1 a momentum, 2 a user block that Go refuses at
this point), the length as big-endian `u32`, and the wire bytes. The `.json` file next to it has the
genesis, the parameters, the counts and the hash of the final state, and the flags with which `run.sh`
makes the same chain (`-vector <path>` writes it).

## Files

| Path | Content |
| --- | --- |
| `driver/` | the Go driver; `build.sh` compiles it inside the exported go-zenon-v1 module because it uses internal packages |
| `rsnode/` | the Rust node, a crate outside the workspace; its core is `crates/zenon-node/tests/v1_execution/mod.rs` |
| `rsnode.sh` | runs cargo on `rsnode/`, for `build.sh` and for CI, which lints it with `./rsnode.sh clippy` |
| `selftest.py`, `fault_node.py` | runs with a broken Rust node, with senseless flags or stopped in the middle, and the exit code and last line they must give |
| `chains.py` | how `batch.py`, `mutate.py` and `selftest.py` start `run.sh` and end it |
| `hook.py` | build overlay that reports why Go reverted a call; it changes no behaviour, and `vectors.sh` does not use it |
