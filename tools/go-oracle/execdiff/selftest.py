#!/usr/bin/env python3
"""Checks that the harness itself notices when it cannot compare, or did not compare, the two nodes.

  selftest.py                 every case, a few seconds with 4 jobs
  selftest.py --match dump    only the cases whose name matches the regular expression

A case is a run with a fault that fault_node.py puts into the answers of the Rust node, or with flags
that make no sense, and the exit code and the last line it must give. Other cases stop a script while its
nodes hang, or run the command that a test vector gives for its chain. No case may leave a process or a
temporary folder behind. mutate.py checks changed contracts.
The binaries are those of build.sh; EXECDIFF_BIN and EXECDIFF_RSNODE choose others.
"""
import argparse
import fcntl
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

from batch import other_reasons
from chains import Chains

HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("EXECDIFF_WORK", HERE.parents[2] / "target/execdiff")).resolve()
DRIVER = os.environ.get("EXECDIFF_BIN", str(WORK / "bin/execdiff-hook"))
NODE = os.environ.get("EXECDIFF_RSNODE", str(WORK / "bin/rsnode"))
SHORT = "-mode random -n 12 -seed 3 -sporks A2,B2,H2,P2"
RISES = "-mode random -n 30 -seed 33 -sporks A2,B2,H2,P2,D2,E2 -pow 100 -gossip"  # the PoW price rises
RIVALS = "-mode random -n 20 -seed 3 -sporks A2,B2,H2,P2 -gossip -rivals 50"
LATE = "-mode random -n 14 -seed 8 -sporks D2 -gossip -rivals 100 -pow 60"  # a momentum takes neither of two blocks
FIRST = "-mode random -n 84 -seed 8004 -sporks A2,B2,H2,P2,D40,R50,E60 -gossip -rivals 40 -pow 50"  # which are the first that wait
SYNC = "-mode sync -n 5 -rounds 6 -seed 13 -sporks A2,B2,H2,P2"
SMALL = "-mode limits -sporks D2 -limits 5,6,20,12"
NO_FAULT = "import 9999 die"
AGREE, BROKEN, DIVERGED = (0, "^AGREE "), 2, 3

# Name, flags of the run (several runs: with && between them), fault ("missing": there is no node at all,
# "locked": the folder of the run is in use; several faults, one for each run: with && between them), exit
# code and last line.
CASES = [
    ("control", SHORT, NO_FAULT, *AGREE),
    ("control-refusal", SHORT, "import 5 refuse", DIVERGED, "^DIVERGED rust refused momentum 6 "),
    # A node that is not there or ends is no node that refuses.
    ("missing-node", SHORT, "missing", BROKEN, "the rust node failed: .*no such file"),
    ("genesis-missing-node", "-mode known -case 1.7", "missing", BROKEN, "the rust node failed: .*no such file"),
    ("genesis-dead-node", "-mode known -case 1.7", "init 1 die", BROKEN, "the rust node failed: .*exit status 9"),
    ("genesis-refuses-all", "-mode known -case 1.7", "init 1 refuse", DIVERGED, "^DIVERGED genesis with 1 pillars"),
    ("genesis-dead-on-refused", "-mode known -case 1.7", "refused-init 1 die", BROKEN, "the rust node failed: .*exit status 9"),
    ("genesis-accepts-refused", "-mode known -case 1.7", "refused-init 1 accept", DIVERGED, "^DIVERGED genesis with 0 pillars"),
    ("other-genesis", SHORT, "init 1 other-genesis", DIVERGED, "^DIVERGED go starts from the genesis, rust says another genesis hash: 0{64} "),
    ("dead-on-import", SHORT, "import 5 die", BROKEN, "exit status 9.* on momentum 6 "),
    ("dead-on-produce", f"{SHORT} -producer rust", "produce 5 die", BROKEN, "exit status 9.* while it made momentum 6 "),
    ("no-momentum-made", f"{SHORT} -producer rust", "produce 5 slot-before", DIVERGED, "^DIVERGED producer rust failed at height 6 .*: the producer made no momentum and reported no error "),
    ("dead-on-gossip", f"{SHORT} -gossip", "submit 7 die", BROKEN, r"exit status 9.* on user block \w{64} \("),
    ("dead-on-refused-block", f"{SHORT} -gossip", "refused-submit 1 die", BROKEN, r"exit status 9.* on user block \w{64} \("),
    ("dead-on-forgery", f"{SHORT} -forge 100 -forge-kinds ^no-seal$", "import 1 die", BROKEN, r"exit status 9.* on a forged momentum 2 \(no-seal\)"),
    ("forge-compares-state", f"{SHORT} -forge 100 -forge-end 6 -forge-kinds ^drop-user$", NO_FAULT, 0, "dumps=2 .* ENDED EARLY: both nodes accepted drop-user as momentum"),
    ("forge-state-differs", f"{SHORT} -forge 100 -forge-end 6 -forge-kinds ^drop-user$", "dump 2 drop-line", DIVERGED, "state differs"),
    ("forge-ends-in-time", "-mode empty -n 2 -seed 1 -forge 100 -forge-kinds ^next-slot-10s$", NO_FAULT, 0, "ENDED EARLY: both nodes accepted next-slot-10s as momentum 3"),
    ("forge-without-forgery", f"{SHORT} -forge 100 -forge-kinds ^user-cheap$", NO_FAULT, BROKEN, "-forge offered no momentum"),
    ("foreign-blocks", f"{SHORT} -foreign ^unhashed-", NO_FAULT, 0, r"^AGREE .* foreign=[1-9]\d*$"),
    ("foreign-without-change", "-mode empty -n 5 -foreign ^unhashed-", NO_FAULT, BROKEN, "-foreign changed no momentum"),
    # What Go refuses is in no momentum of -foreign; with -forge the verdicts on it are compared.
    ("foreign-accepts-refused", f"{SHORT} -foreign ^stale- -forge 100 -forge-kinds ^stale- -forge-end 1000", "refused-import 1 accept", DIVERGED, r"forged momentum .*\(stale-.*go says .*rust says <nil>"),
    # A node whose clock runs ahead does not see that a momentum comes from the future.
    ("early-momentum", f"{SHORT} -forge 100 -forge-kinds ^early", NO_FAULT, *AGREE),
    ("late-clock", f"{SHORT} -forge 100 -forge-kinds ^early-11s$", "import 1 late-clock", DIVERGED, r"\(early-11s\): go says .* in the future .* rust says <nil>"),
    ("late-clock-next-slot", f"{SHORT} -forge 100 -forge-kinds ^next-slot-11s$", "import 1 late-clock", DIVERGED, r"\(next-slot-11s\): go says .* in the future .* rust says <nil>"),
    ("pool-without-gossip", "-mode pool -sporks A2,B2,H2,P2,D2,R30", NO_FAULT, BROKEN, "-mode pool: needs -gossip"),
    ("pool-without-spork", "-mode pool -sporks A2,B2,H2,P2,D2 -gossip", NO_FAULT, BROKEN, r"^HARNESS ERROR after momentum 40 account \w+ has 1 blocks and 1 in the pool, and the last one is 2, not 1 and 0 "),
    ("gossip-without-block", "-mode empty -n 5 -gossip", NO_FAULT, BROKEN, "-gossip compared no verdict"),
    ("dead-on-dump", SHORT, "dump 2 die", BROKEN, "exit status 9"),
    # This script sends its last block, the 323rd, after its last momentum.
    ("gossip-on-last-block", "-mode boundary -sporks none -gossip", "submit 323 refuse", DIVERGED, "send admission from RPC differs"),
    # The state is compared line by line, and a dump that is no sorted list of all keys is an error.
    ("dump-repeats-line", SHORT, "dump 2 repeat-line", DIVERGED, "line 2: key .* does not follow"),
    ("dump-swaps-lines", SHORT, "dump 2 swap-lines", DIVERGED, "line 2: key .* does not follow"),
    ("dump-drops-line", SHORT, "dump 2 drop-line", DIVERGED, "rust=<absent>"),
    ("dump-without-value", SHORT, "dump 2 no-value", DIVERGED, "line 8 is no key and value"),
    ("dump-miscounted", SHORT, "dump 2 miscount", DIVERGED, "1516 lines, but the node counted 1517"),
    ("garbage-on-import", SHORT, "import 5 garbage", BROKEN, "answer .* on momentum 6 "),
    ("garbage-on-gossip", f"{SHORT} -gossip", "submit 7 garbage", BROKEN, r"answer .* on user block \w{64} \("),
    ("garbage-on-forgery", f"{SHORT} -forge 100 -forge-kinds ^no-seal$", "import 1 garbage", BROKEN, r"answer .* on a forged momentum 2 \(no-seal\)"),
    ("reason-without-text", f"{SHORT} -producer rust", "produce 5 short-reason", BROKEN, "^HARNESS ERROR the rust node failed: reason "),
    ("bad-exit", SHORT, "quit 1 bad-exit", BROKEN, "the rust node failed: shutdown: exit status 7"),
    # The first run keeps its chain and the second reads it.
    ("bad-exit-of-replay", f"{SHORT} && -mode replay", "quit 1 bad-exit", BROKEN, "the rust node failed: shutdown: exit status 7"),
    ("replay", f"{SHORT} -keep && -mode replay", NO_FAULT, 0, r"^AGREE replay of \d+ momentums dumps=1$"),
    ("replay-refused-at-end", f"{SHORT} && -mode replay", "import 5 refuse", DIVERGED, "^DIVERGED momentum 6: go says <nil>, rust says refused by fault_node.py replay of 5 momentums "),
    ("replay-refused-before", f"{SHORT} -producer rust -keep && -mode replay", "import 5 refuse", DIVERGED, "^DIVERGED momentum 6: go says <nil>, rust says refused by fault_node.py replay of 12 momentums "),
    ("replay-dead-on-import", f"{SHORT} && -mode replay", "import 5 die", BROKEN, "exit status 9.* on momentum 6 "),
    ("replay-state-differs", f"{SHORT} -keep && -mode replay", f"{NO_FAULT} && dump 1 drop-line", DIVERGED, "^DIVERGED state differs .*rust=<absent>"),
    ("replay-other-genesis", f"{SHORT} -keep && -mode replay", f"{NO_FAULT} && init 1 other-genesis", DIVERGED, "^DIVERGED go starts from the genesis, rust says another genesis hash: 0{64} "),
    ("replay-without-chain", "-mode replay", NO_FAULT, BROKEN, "^HARNESS ERROR .*meta.json: no such file"),
    # The chain has 13 momentums. The first two dumps are those of the chain itself.
    ("rollback", f"{SHORT} -rollbacks 1,12", NO_FAULT, 0, "^AGREE .* dumps=6 rollbacks=2$"),
    ("rollback-refused", f"{SHORT} -rollbacks 1,5", "rollback 2 refuse", DIVERGED, '^DIVERGED rollback from 13 to 8: go says "from 13 .*" <nil>, rust says "" refused by fault_node.py .* rollbacks=1$'),
    ("rollback-of-another-cache", f"{SHORT} -rollbacks 5", "rollback 1 other-rollback", DIVERGED, "^DIVERGED rollback from 13 to 8: go says .* cache popped 13 -> 8.* rust says .* cache reset 13 -> 8"),
    ("rollback-state-differs", f"{SHORT} -rollbacks 5", "dump 3 drop-line", DIVERGED, r"^DIVERGED state differs at height 8 .*rust=<absent>.*, after the rollback from 13 to 8 "),
    ("rollback-refuses-again", f"{SHORT} -rollbacks 5", "import 14 refuse", DIVERGED, "^DIVERGED momentum 10: go says <nil>, rust says refused by fault_node.py, after the rollback from 13 to 8 "),
    ("rollback-other-state-again", f"{SHORT} -rollbacks 5", "dump 4 drop-line", DIVERGED, "^DIVERGED state differs at height 13 .*rust=<absent>.*, after the rollback from 13 to 8 "),
    ("dead-on-rollback", f"{SHORT} -rollbacks 5", "rollback 1 die", BROKEN, "exit status 9.*, at the rollback from 13 to 8 "),
    ("missing-node-on-disk", f"{SHORT} -rollbacks 5", "missing", BROKEN, "the rust node failed: .*no such file"),
    ("rollback-below-genesis", f"{SHORT} -rollbacks 13", NO_FAULT, BROKEN, "^HARNESS ERROR a chain of 13 momentums can not go back by 13 "),
    ("rollback-by-nothing", f"{SHORT} -rollbacks 1,0", NO_FAULT, BROKEN, '-rollbacks 1,0: "0" is no number from 1 on'),
    ("rollback-after-forgery", f"{SHORT} -rollbacks 1 -forge 100", NO_FAULT, BROKEN, "-rollbacks 1: goes without -forge"),
    # A node that takes what Go refuses.
    ("accepts-refused-block", f"{SHORT} -gossip", "refused-submit 1 accept", DIVERGED, "send admission from RPC differs .*go says .*rust says <nil>"),
    ("accepts-refused-forgery", f"{SHORT} -forge 100", "refused-import 1 accept", DIVERGED, "forged momentum .*go says .*rust says <nil>"),
    # A block that pays only the price before a rise is one for the pool if a peer sends it, and only then.
    ("late-block", RISES, NO_FAULT, 0, "^AGREE .* peer-only=8$"),
    ("late-block-from-rpc", RISES, "submit all as-peer", DIVERGED, "send admission from RPC differs .*go says block price is too small, rust says <nil>"),
    ("late-block-from-peer", RISES, "peer-submit all as-rpc", DIVERGED, "send admission from a peer differs .*go says <nil>, rust says .*block price is too small.* peer-only=0$"),
    ("accepts-refused-from-peer", f"{SHORT} -gossip", "refused-peer-submit 1 accept", DIVERGED, "send admission from a peer differs .*rust says <nil>"),
    # The pools must have the same last block of every account: before a block, before and after a momentum,
    # and at the end. Each case fails if its own comparison is left out: the ten verdicts are those before
    # momentum 2, and five momentums make eleven comparisons of all accounts.
    ("last-block-before-send", f"{SHORT} -gossip", "last_block 1 other-height", DIVERGED, r"^DIVERGED last block of \w+ differs after momentum 1: go has 1 (\w{64}) \(0 waiting\), rust has 2 \1 \(0 waiting\) .* verdicts=0 "),
    ("last-block-before-momentum", "-mode empty -n 5 -gossip", "last_blocks 1 other-hash", DIVERGED, r"^DIVERGED last block of \w+ differs after momentum 1: go has 1 \w{64} \(0 waiting\), rust has 1 0{64} \(0 waiting\) "),
    ("last-block-after-momentum", f"{SHORT} -gossip", "last_blocks 2 other-hash", DIVERGED, r"^DIVERGED last block of \w+ differs after momentum 2: .*, rust has \d+ 0{64} .* verdicts=10 "),
    ("last-block-at-the-end", "-mode empty -n 5 -gossip", "last_blocks 11 other-hash", DIVERGED, r"^DIVERGED last block of \w+ differs after momentum 6: "),
    ("last-block-still-waits", f"{SHORT} -gossip", "last_blocks 2 one-more-waits", DIVERGED, r"^DIVERGED last block of \w+ differs after momentum 2: go has (\d+ \w{64}) \(0 waiting\), rust has \1 \(1 waiting\) "),
    ("last-block-without-number", "-mode empty -n 5 -gossip", "last_blocks 2 no-waiting", BROKEN, r"^HARNESS ERROR the rust node failed: no number of waiting blocks for z1\w+ "),
    ("last-block-missing", "-mode empty -n 5 -gossip", "last_blocks 2 no-last-block", BROKEN, r"^HARNESS ERROR the rust node failed: the last blocks of \d+ accounts instead of \d+ "),
    # Without -gossip, too, an account goes on after the spork at height 10 has dropped its waiting block.
    ("send-after-dropped-block", "-mode random -n 30 -ops 150 -seed 3 -sporks A2,B2,H2,P2,D2,E10,R17,L25", NO_FAULT, *AGREE),
    ("send-after-lost-block", f"{SHORT} -producer rust", "last_block 1 other-height", BROKEN, r"^HARNESS ERROR block 3 of \w+ does not follow the last one that rust has: .*previous block is missing"),
    # Competing blocks: the verdict on one, and which one both have after they got each other's.
    ("rivals", RIVALS, NO_FAULT, 0, r"^AGREE .* rivals=[1-9]\d*$"),
    ("rival-refused", RIVALS, "submit 31 refuse", DIVERGED, "for a rival of a waiting block: go says <nil>, rust says refused"),
    ("rival-accepted", RIVALS, "refused-submit 1 accept", DIVERGED, "for a rival .*: go says .*, rust says <nil>"),
    ("rival-not-exchanged", RIVALS, "last_block 24 other-hash", DIVERGED, "after the first got block"),
    ("rivals-of-an-older-momentum", LATE, NO_FAULT, 0, r"^AGREE .* rivals=[1-9]\d*$"),
    ("third-block-refused", FIRST, "submit 1000 refuse", DIVERGED, "for a third block: go says <nil>, rust says refused"),
    ("rivals-without-gossip", f"{SHORT} -rivals 50", NO_FAULT, BROKEN, "-rivals 50: needs -gossip"),
    ("rivals-of-nobody", f"{SHORT} -gossip -rivals 1 -n 2", NO_FAULT, BROKEN, "-rivals offered no competing block"),
    # Batches: the verdict, the momentum and the peer it names, the frontier, the pools and the state.
    ("sync", SYNC, NO_FAULT, 0, r"^AGREE .* batches=[1-9]\d* reorgs=[1-9]\d* deepest=[1-9]\d*$"),
    ("sync-without-branch", "-mode sync -n 5 -rounds 1 -seed 2", NO_FAULT, BROKEN, "-mode sync replaced no momentum"),
    ("batch-not-taken", SYNC, "taken-batch 1 other-verdict", DIVERGED, r"^DIVERGED a batch of \d+ to momentum .*: go says taken .*, rust says misplaced "),
    ("batch-other-momentum", SYNC, "rejected-batch 1 blames-other-momentum", DIVERGED, r"go says rejected because of momentum (\d+) \w{64} .*, rust says rejected because of momentum \1 0{64} "),
    ("batch-other-height", SYNC, "rejected-batch 1 blames-next-momentum", DIVERGED, "go says rejected .*, rust says rejected "),
    ("batch-other-peer", SYNC, "rejected-batch 1 blames-other-peer", DIVERGED, r"go says rejected because of (momentum \d+ \w{64}) from peer .*, rust says rejected because of \1 from peer "),
    ("batch-without-quarantine", SYNC, "rejected-batch 1 dropped", DIVERGED, r"go says rejected because of (momentum \d+ \w{64} from peer \d+) .*, rust says dropped because of \1 "),
    ("batch-refused", SYNC.replace("13", "17"), NO_FAULT, *AGREE),
    ("batch-refused-otherwise", SYNC.replace("13", "17"), "refused-batch 1 other-reason", DIVERGED, r"go says refused \(auto-received block .*, rust says refused \(refused by "),
    ("batch-other-frontier", SYNC, "taken-batch 1 other-frontier", DIVERGED, "go says taken .* rust says taken .* and is at \\d+ 0{64} "),
    ("batch-taken-in-part", SYNC, "taken-batch 1 takes-fewer", DIVERGED, r"go says taken .* and is at (\d+) (\w{64}), rust says taken .* and is at (?!\1 )\d+ \2 "),
    ("batch-without-its-end", SYNC, "import_batch 1 without-last", DIVERGED, "go says taken .* rust says taken "),
    ("batch-from-the-future", SYNC, "import_batch all late-clock", DIVERGED, r"\(too early\).*go says rejected .* in the future .*, rust says taken "),
    ("batch-without-verdict", SYNC, "import_batch 2 no-verdict", BROKEN, "^HARNESS ERROR the rust node failed: no verdict on a batch "),
    ("dead-on-batch", SYNC, "import_batch 2 die", BROKEN, r"exit status 9.*, on a batch of \d+ to momentum "),
    ("batch-leaves-other-pool", SYNC, "last_blocks 4 one-more-waits", DIVERGED, r"^DIVERGED last block of \w+ differs .*, after a batch of "),
    ("batch-leaves-other-state", SYNC, "dump 4 drop-line", DIVERGED, "^DIVERGED state differs .*rust=<absent>.*, after a batch of "),
    ("sync-of-two-momentums", "-mode sync -n 2", NO_FAULT, BROKEN, "-n 2: must be at least 3"),
    # The limits of the pools: one block too many, and one that has waited too long.
    ("limits", SMALL, NO_FAULT, *AGREE),
    ("pool-takes-one-more", SMALL, "refused-submit 1 accept", DIVERGED, "send admission from RPC differs .*: go says chain: account uncommitted pool limit reached, rust says <nil>"),
    ("pool-refuses-otherwise", SMALL, "refused-submit 1 refuse", DIVERGED, "one block too many .* as from RPC, .*: go says chain: account uncommitted pool limit reached, rust says refused by "),
    ("pool-refuses-peers-otherwise", SMALL, "peer-submit 1 refuse", DIVERGED, "one block too many .* as from a peer, .*: go says chain: account uncommitted pool limit reached, rust says refused by "),
    ("block-waits-too-long", SMALL, "last_blocks 6 one-more-waits", DIVERGED, r"^DIVERGED last block of \w+ differs after momentum 22: go has .* \(0 waiting\), rust has .* \(1 waiting\), "),
    ("limits-of-zero", "-mode sync -limits 5,0,20,12", NO_FAULT, BROKEN, "-limits 5,0,20,12: needs four numbers from 1 on"),
    ("limits-too-small", "-mode limits -limits 2,6,20,12", NO_FAULT, BROKEN, "-limits 2,6,20,12: -mode limits needs room for three blocks of an account, "),
    ("limits-too-short", "-mode limits -limits 5,6,20,3", NO_FAULT, BROKEN, "-limits 5,6,20,3: -mode limits needs room for .* and four momentums"),
    ("limits-ignored", f"{SHORT} -limits 5,6,20,12", NO_FAULT, BROKEN, "-mode random ignores -limits"),
    ("hangs-on-import", f"{SHORT} -timeout 1s", "import 5 hang", BROKEN, "no answer within 1s .* on momentum 6 "),
    ("hangs-at-the-genesis", f"{SHORT} -timeout 1s", "init 1 hang", BROKEN, "no answer within 1s .* at the genesis"),
    ("folder-in-use", SHORT, "locked", BROKEN, "another run uses "),
    # Flags that a run would ignore.
    ("unknown-mode", "-mode boundry", NO_FAULT, BROKEN, "unknown mode"),
    ("unknown-producer", f"{SHORT} -producer Rust", NO_FAULT, BROKEN, "-producer Rust: must be go or rust"),
    ("unknown-spork", "-mode empty -sporks A2,X2", NO_FAULT, BROKEN, 'no spork "X2"'),
    ("ignored-flag", "-mode boundary -pow 30", NO_FAULT, BROKEN, "-mode boundary ignores -pow"),
    ("flag-after-a-word", f"{SHORT} -gossip true -forge 100", NO_FAULT, BROKEN, '"true" is no flag'),
    ("genesis-ignores-gossip", "-mode known -case 1.7 -gossip", NO_FAULT, BROKEN, "-mode known -case 1.7 ignores -gossip"),
    ("genesis-ignores-forge", "-mode known -case 1.7 -forge 100", NO_FAULT, BROKEN, "-mode known -case 1.7 ignores -forge"),
    ("genesis-ignores-producer", "-mode known -case 1.7 -producer rust", NO_FAULT, BROKEN, "-mode known -case 1.7 ignores -producer"),
    ("vector-without-gossip", f"{SHORT} -vector /nonexistent/x", NO_FAULT, BROKEN, "-vector /nonexistent/x: needs a path, -gossip, "),
    ("vector-with-time-limit", f"{SHORT} -gossip -secs 5 -vector /nonexistent/x", NO_FAULT, BROKEN, "-vector /nonexistent/x: needs .* and no -forge or -secs"),
    ("foreign-from-rust", f"{SHORT} -producer rust -foreign ^unhashed-", NO_FAULT, BROKEN, "-foreign .*: needs the Go producer"),
    ("foreign-seal", f"{SHORT} -foreign ^seal$", NO_FAULT, BROKEN, "-foreign .*: seal does not change the blocks alone"),
    ("foreign-kinds-unknown", f"{SHORT} -foreign ^plasma$", NO_FAULT, BROKEN, "-foreign .*: no forgery matches"),
    ("script-ignores-seed", "-mode boundary -seed 5", NO_FAULT, BROKEN, "-seed 5: -mode boundary uses it only with -forge"),
    # Values with which a run would compare nothing, or not what they say.
    ("no-momentum", "-mode empty -n 0", NO_FAULT, BROKEN, "-n 0: must be at least 1"),
    ("no-random-momentum", "-mode random -n -5", NO_FAULT, BROKEN, "-n -5: must be at least 1"),
    ("negative-forge", f"{SHORT} -forge -100", NO_FAULT, BROKEN, "-forge -100: must be from 0 to 100"),
    ("forge-above-100", f"{SHORT} -forge 101", NO_FAULT, BROKEN, "-forge 101: must be from 0 to 100"),
    ("negative-pow", f"{SHORT} -pow -30", NO_FAULT, BROKEN, "-pow -30: must be from 0 to 100"),
    ("pow-above-100", f"{SHORT} -pow 101", NO_FAULT, BROKEN, "-pow 101: must be from 0 to 100"),
    ("negative-secs", f"{SHORT} -secs -1", NO_FAULT, BROKEN, "-secs -1: must be at least 0"),
    ("negative-dump-every", f"{SHORT} -dump-every -3", NO_FAULT, BROKEN, "-dump-every -3: must be at least 0"),
    ("negative-ops", f"{SHORT} -ops -1", NO_FAULT, BROKEN, "-ops -1: must be at least 0"),
    ("forge-kinds-no-expression", f"{SHORT} -forge 100 -forge-kinds (", NO_FAULT, BROKEN, "^HARNESS ERROR -forge-kinds .*missing closing"),
    ("live-at-height-0", f"{SHORT},D0 -live D", NO_FAULT, BROKEN, '"D0" has no height from 1 on'),
    ("live-never-active", "-mode random -n 12 -seed 3 -live D", NO_FAULT, BROKEN, "no momentum was made under spork D"),
    # A forged momentum 7 ends this chain before the spork is in force.
    ("live-ended-before", "-mode scenario -sporks A2,B2,H2,P2 -live D -forge 100 -forge-end 4 -forge-kinds ^drop-user$", NO_FAULT, BROKEN, "no momentum was made under spork D"),
    ("live-too-late", "-mode scenario -sporks A2,H2,P2 -live B", NO_FAULT, BROKEN, "-live B: -mode scenario sets up the bridge before"),
    ("live-in-genesis", f"{SHORT} -live B", NO_FAULT, BROKEN, "-live B: already active from the genesis"),
]


# Name, script, signal it gets while its nodes hang (None: no signal), number of nodes, exit code and output.
BATCH = "batch.py --jobs 2 --file {chains}"
FAKE_CARGO = '#!/bin/sh\nprintf "started $$ $$\\nhit\\n" >>"$EXECDIFF_FAULT_LOG"\nexec sleep 3600\n'
STOPPED = [
    ("sigterm-to-run", f"run.sh chain {SHORT}", signal.SIGTERM, 1, 2, "^HARNESS ERROR stopped by a signal: terminated"),
    ("sigint-to-run", f"run.sh chain {SHORT}", signal.SIGINT, 1, 2, "^HARNESS ERROR stopped by a signal: interrupt"),
    ("sigterm-to-batch", BATCH, signal.SIGTERM, 2, 2, "^stopped by SIGTERM$"),
    ("sigint-to-batch", BATCH, signal.SIGINT, 2, 2, "^stopped by SIGINT$"),
    ("sigterm-to-build", "mutate.py rust-pool-panics", signal.SIGTERM, 1, 2, "^stopped by SIGTERM$"),
    ("timeout-of-batch", f"{BATCH} --match a --timeout 3", None, 1, 2, "no result after 3 seconds"),
    ("sigterm-to-vectors", "vectors.sh --check", signal.SIGTERM, 5, 143, "^HARNESS ERROR stopped by a signal: terminated"),
    ("sigint-to-vectors", "vectors.sh --check", signal.SIGINT, 5, 130, "^HARNESS ERROR stopped by a signal: terminated"),
]

# A script whose command answers SIGTERM with a SIGTERM to the script, which is cleaning up then, and ends
# a second later. Name, how the script leaves its block, exit code and output.
LEAVE = """
import sys, time
from pathlib import Path
from chains import Chains
folder = Path(sys.argv[1])
command = "trap 'kill $PPID; sleep 1; touch ended; exit' TERM; touch ready; while :; do sleep 0.1; done"
with Chains(1) as chains:
    chains.pool.submit(chains.run, ["sh", "-c", command], cwd=folder)
    while not (folder / "ready").exists():
        time.sleep(0.05)
    """
TWO_SIGNALS = (
    "import signal; both = (signal.SIGINT, signal.SIGTERM); signal.pthread_sigmask(signal.SIG_BLOCK, both); "
    "[signal.raise_signal(x) for x in both]; signal.pthread_sigmask(signal.SIG_UNBLOCK, both)"
)
LEFT = [
    ("sigterm-while-leaving", "pass", 2, r"\Astopped by SIGTERM\Z"),
    ("sigterm-after-an-error", "raise ValueError('no chain')", 2, r"\Astopped by SIGTERM\nTraceback (.*\n)*ValueError: no chain\Z"),
    ("two-signals-at-once", TWO_SIGNALS, 2, r"\Astopped by SIGINT\Z"),
]

# Name and flags of a chain that is written as a test vector, and again with the command in its header.
VECTORS = [("command-of-vector", RISES)]

# Name and flags of a chain that is written as a test vector, and fault of a second run for the same files.
KEPT = [("vector-of-failed-run", f"{SHORT} -gossip", "import 5 refuse")]

# Name, content of a stats.json, and the reasons that batch.py has to read there.
READ = [
    (
        "reasons-added-up",
        '{"batches": {"whole|misplaced|a|b": 2, "some|misplaced|a|b": 3, "some|taken||": 4, "some|refused|a|b|c": 1, "some|refused|a|a": 5}}',
        {"misplaced: go says a, rust says b": 5, "refused: go says a, rust says b|c": 1},
    ),
    ("reasons-of-a-killed-run", '{"batches": {"whole|mispl', {}),
]


def left_behind(log, folders):
    """The processes in log that still run after a moment, which it kills, and the folders that still exist."""
    started = [line.split()[1:] for line in log.read_text().splitlines() if line.startswith("started")]
    pids = {int(pid) for pair in started for pid in pair}
    for _ in range(50):
        pids = {pid for pid in pids if alive(pid)}
        if not pids:
            break
        time.sleep(0.1)
    for pid in pids:
        os.kill(pid, signal.SIGKILL)
    return [f"process {pid}" for pid in pids] + [f"folder {folder}" for folder in folders if folder.exists()]


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def fault_env(fault, folder):
    log = folder / "nodes.log"
    log.write_text("")
    return log, dict(
        os.environ, EXECDIFF_FAULT=fault, EXECDIFF_REAL_RSNODE=NODE, EXECDIFF_BIN=DRIVER,
        EXECDIFF_RSNODE=str(HERE / "fault_node.py"), EXECDIFF_FAULT_LOG=str(log),
    )


def run(chains, case):
    name, flags, fault, code, expected = case
    folder = WORK / "runs" / f"selftest-{name}"
    if folder.exists():
        shutil.rmtree(folder)  # A replay must not find the chain of an older selftest.
    folder.mkdir(parents=True)
    log, env = fault_env(fault, folder)
    if fault == "missing":
        env["EXECDIFF_RSNODE"] = "/nonexistent/rsnode"
    lock = os.open(folder, os.O_RDONLY)
    if fault == "locked":
        fcntl.flock(lock, fcntl.LOCK_EX)
    faults = fault.split(" && ")
    for i, one in enumerate(flags.split(" && ")):
        env["EXECDIFF_FAULT"] = faults[min(i, len(faults) - 1)]
        got, out, err = chains.run([HERE / "run.sh", folder.name, *one.split()], env=env)
    os.close(lock)
    last = (out.strip().splitlines() or [err.strip()[-300:] or "no output"])[-1]
    left = left_behind(log, [folder / "scratch", folder / "go-data"])
    return name, got == code and re.search(expected, last), f"exit {got}: {last}", left


def stop(chains, case):
    name, command, number, nodes, code, expected = case
    work = WORK / "runs" / f"selftest-{name}"
    if work.exists():
        shutil.rmtree(work)
    (work / "bin").mkdir(parents=True)
    (work / "bin/execdiff").symlink_to(DRIVER)  # for vectors.sh
    (work / "stage").symlink_to(WORK / "stage")  # for mutate.py, and so is the cargo that hangs
    (work / "bin/cargo").write_text(FAKE_CARGO)
    (work / "bin/cargo").chmod(0o755)
    (work / "chains").write_text("".join(f"{x} {SHORT}\n" for x in "abc"))
    log, env = fault_env("import 5 hang", work)
    env.update(EXECDIFF_WORK=str(work), PATH=f"{work / 'bin'}:{env['PATH']}")

    def send(process):
        end = time.monotonic() + 30
        while process.poll() is None and log.read_text().count("hit") < nodes:
            if time.monotonic() > end:
                raise subprocess.TimeoutExpired(process.args, 30)
            time.sleep(0.05)
        process.send_signal(number)

    script, *args = command.format(chains=work / "chains").split()
    got, out, err = chains.run(
        [HERE / script, *args], timeout=30, meanwhile=number and send, env=env
    )
    output = (out + err).strip()
    left = left_behind(log, [*work.glob("runs/*/scratch"), *work.glob("vectors.*")])
    started = log.read_text().count("started")
    right = got == code and re.search(expected, output, re.MULTILINE) and started == nodes
    return name, right, f"exit {got}, {started} nodes: {output[-300:]}", left


def leave(chains, case):
    name, last, code, expected = case
    folder = WORK / "runs" / f"selftest-{name}"
    folder.mkdir(parents=True, exist_ok=True)
    for file in ("ready", "ended"):
        (folder / file).unlink(missing_ok=True)
    got, out, err = chains.run([sys.executable, "-c", LEAVE + last, folder], timeout=30, cwd=HERE)
    output = (out + err).strip()
    left = [] if (folder / "ended").exists() else ["the command"]
    return name, got == code and re.search(expected, output, re.MULTILINE), f"exit {got}: {output[-300:]}", left


def again(chains, case):
    name, flags = case
    folder = WORK / "runs" / f"selftest-{name}"
    if folder.exists():
        shutil.rmtree(folder)
    folder.mkdir(parents=True)
    log, env = fault_env(NO_FAULT, folder)
    vectors = []
    for path in (folder / "first", folder / "second"):
        got, out, err = chains.run([HERE / "run.sh", folder.name, *flags.split(), "-vector", path], env=env)
        if got != 0:
            return name, False, f"exit {got}: {(out + err).strip()[-300:]}", left_behind(log, [])
        vectors.append([path.with_suffix(end).read_bytes() for end in (".json", ".chain")])
        flags = json.loads(vectors[-1][0])["command"]
    return name, vectors[0] == vectors[1], f"command: {flags}", left_behind(log, [folder / "scratch"])


def keep(chains, case):
    name, flags, fault = case
    folder = WORK / "runs" / f"selftest-{name}"
    if folder.exists():
        shutil.rmtree(folder)
    (folder / "vector").mkdir(parents=True)
    log, env = fault_env(NO_FAULT, folder)
    states, results = [], []
    for one, code in ((NO_FAULT, 0), (fault, DIVERGED)):
        env["EXECDIFF_FAULT"] = one
        got, out, err = chains.run([HERE / "run.sh", folder.name, *flags.split(), "-vector", folder / "vector/x"], env=env)
        results.append(got == code)
        states.append({file.name: file.read_bytes() for file in (folder / "vector").iterdir()})
    sizes = [{file: len(content) for file, content in sorted(state.items())} for state in states]
    right = all(results) and states[0] == states[1] and set(states[0]) == {"x.chain", "x.json"}
    return name, right, f"exit {got}: {sizes[0]}, then {sizes[1]}", left_behind(log, [folder / "scratch"])


def read(_, case):
    name, stats, expected = case
    folder = WORK / "runs" / f"selftest-{name}"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "stats.json").write_text(stats)
    got = other_reasons(folder.name)
    return name, got == expected, str(dict(got)), []


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--match", default="")
    args = parser.parse_args()
    signal.signal(signal.SIGINT, signal.default_int_handler)  # a shell script starts its jobs without it
    kinds = ((run, CASES), (again, VECTORS), (keep, KEPT), (stop, STOPPED), (leave, LEFT), (read, READ))
    selected = [(f, c) for f, cases in kinds for c in cases if re.search(args.match, c[0])]
    wrong = 0
    with Chains(args.jobs) as chains:
        for name, right, result, left in chains.map(lambda x: x[0](chains, x[1]), selected):
            right = right and not left
            wrong += not right
            print(f"{'ok   ' if right else 'WRONG'} {name:24} {result[:150]!r}", flush=True)
            if left:
                print(f"      left behind: {', '.join(left)}")
    print(f"{len(selected)} cases, {wrong} wrong")
    return 1 if wrong or not selected else 0


if __name__ == "__main__":
    sys.exit(main())
