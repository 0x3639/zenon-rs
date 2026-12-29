#!/usr/bin/env python3
"""Runs many chains and reports every one that does not agree.

  batch.py                       the standard set: 578 chains, about 10 minutes with 4 jobs
  batch.py --known               chains on which zenon-rs once differed: 22 chains, under a minute
  batch.py --match 'boundary'    only the runs whose name matches the regular expression
  batch.py --file runs.txt       the runs of a file, one "<name> <driver flags>" per line
  batch.py --list                print the runs instead of starting them

Exit codes: 0 all agree, 3 at least one chain diverged, 2 at least one harness error or stopped by a signal.
"""
import argparse
import json
import os
import random
import re
import sys
from collections import Counter
from pathlib import Path

from chains import Chains

WORK = Path(os.environ.get("EXECDIFF_WORK", Path(__file__).resolve().parents[3] / "target/execdiff"))
PRE = "A2,B2,H2,P2"
ALL = "A2,B2,H2,P2,L2,D2,R2,E2"
PRODUCERS = ("go", "rust")

# Spork sets of the scripted chains: a letter and the height from which the spork is active.
SPORK_SETS = [
    "none", "A2", "H2", "P2", "B2", "L2", "D2", "R2", "E2", "A2,B2", "A2,B2,H2", PRE, ALL,
    "A2,B2,H2,P2,D2,E2", "A2,B2,H2,P2,D2,R2", "A2,B2,H2,P2,L2,R2,E2",
    *(f"{PRE},D{h},E{h + 20},R{h + 40}" for h in (60, 200, 400, 700, 1000, 1300)),
    "A20,B40,H60,P80,L100,D300,R500,E600",
]
# One spork of the genesis is activated by contract calls while the chain runs, alone or as the last.
LIVE = [("none", c) for c in "AHPBLDRE"] + [
    (",".join(s for s in ALL.split(",") if s[0] != c), c) for c in "AHPBLDRE"
]


def random_sporks(rng):
    """Every spork from the start, all of them at one of a few heights, or any subset anywhere."""
    kind = rng.randrange(4)
    if kind == 0:
        return "A2,B2,H2,P2,D2,R2,E2"
    if kind == 1:
        return ",".join(f"{c}2" for c in "AHPBLDRE" if rng.random() < 0.7) or "none"
    if kind == 2:
        late = [f"{c}{rng.randrange(20, 340)}" for c in "DREL" if rng.random() < 0.8]
        return ",".join([PRE] + late)
    return ",".join(f"{c}{rng.randrange(2, 340)}" for c in "AHPBLDRE" if rng.random() < 0.8) or "none"


def standard():
    for mode in ("scenario", "boundary"):
        for producer in PRODUCERS:
            sets = [(sporks, sporks) for sporks in SPORK_SETS]
            sets += [(f"{sporks}-live{live}", f"{sporks} -live {live}") for sporks, live in LIVE]
            for i, (name, sporks) in enumerate(sets):
                if mode == "scenario" and name.endswith("-liveB"):
                    continue  # it sets up the bridge at its start, so the driver refuses this
                gossip = " -gossip" if i % 3 == 0 else ""
                flags = f"-mode {mode} -producer {producer} -sporks {sporks}{gossip}"
                yield f"{mode}-{name}-{producer}", flags
    for i in range(160):
        rng = random.Random(1000 + i)
        extra = " -gossip" if i % 5 == 0 else ""
        extra += " -dump-every 50" if i % 7 == 0 else ""
        producer = PRODUCERS[i % 2]
        flags = f"-mode random -n 400 -seed {1000 + i} -producer {producer} -sporks {random_sporks(rng)}"
        yield f"random-{1000 + i}-{producer}", flags + extra
    seed = 5000
    for focus in ("bridge", "rewards", "govern"):
        for sporks in (PRE, "A2,B2,H2,P2,D2,R2,E2", f"{PRE},D150,E170,R190"):
            for producer in PRODUCERS:
                for _ in range(6):
                    seed += 1
                    flags = f"-mode random -focus {focus} -n 400 -seed {seed} -producer {producer}"
                    yield f"focus-{focus}-{seed}-{producer}", f"{flags} -sporks {sporks}"
    for i in range(10):
        sporks = (PRE, ALL, f"{PRE},D200,R210,E220", "none")[i // 2 % 4]
        producer = PRODUCERS[i % 2]
        mode = "scenario" if i >= 8 else f"random -n 400 -seed {8000 + i}"
        name = f"mainnet-{i}-{producer}"
        yield name, f"-profile mainnet -mode {mode} -producer {producer} -sporks {sporks}"
    for producer in PRODUCERS:
        flags = f"-mode pow -producer {producer} -sporks {PRE},D50,R60,E70"
        yield f"pow-{producer}", flags
        yield f"pow-gossip-{producer}", f"{flags} -gossip"
    for i in range(16):
        sporks = (PRE, "A2,B2,H2,P2,D2,R2,E2", f"{PRE},D150,E170,R190", ALL)[i // 2 % 4]
        producer = PRODUCERS[i % 2]
        flags = f"-mode random -n 400 -pow 30 -seed {9000 + i} -producer {producer} -sporks {sporks}"
        yield f"random-pow-{9000 + i}-{producer}", flags + (" -gossip" if i >= 8 else "")
    # Blocks that the pools drop: at sporks, after 360 momentums, and of accounts that send again.
    for producer in PRODUCERS:
        yield f"pool-{producer}", f"-mode pool -producer {producer} -sporks {PRE},D2,R30 -gossip"
    flags = f"-mode random -n 200 -pow 100 -seed 9022 -producer go -sporks {PRE},D2,E40,R60,L80"
    yield "random-pow-9022-go", f"{flags} -gossip"
    # Every block enters the next momentum, which hides a pool that drops one before.
    yield "random-few-blocks-go", f"-mode random -n 15 -ops 1 -seed 3 -producer go -sporks {PRE} -gossip"
    for i in range(40):
        sporks = (PRE, ALL, f"{PRE},D60,R70,E80", "none")[i % 4]
        flags = f"-mode random -n {400 if i % 5 == 0 else 100} -forge 100 -seed {7000 + i}"
        yield f"forge-{7000 + i}", f"{flags} -sporks {sporks}"
    # Up to 100 momentums the chain cache goes back too, and further it is made again.
    for i in range(12):
        sporks = (PRE, ALL, f"{PRE},D150,E170,R190", "none")[i // 2 % 4]
        mode = "boundary" if i >= 10 else "scenario" if i >= 8 else f"random -n 300 -seed {9100 + i}"
        flags = f"-mode {mode} -producer {PRODUCERS[i % 2]} -sporks {sporks}"
        yield f"rollback-{i}-{PRODUCERS[i % 2]}", f"{flags} -rollbacks 1,30,71,100,101,{(150, 260)[i // 2 % 2]}"
    # Blocks that pay too little while the work price is raised.
    flags = "-mode pow -forge 100 -forge-kinds ^user-cheap$"
    yield "forge-price-floor", f"{flags} -sporks {PRE},D50,R60,E70"
    # Contract blocks with bytes that no block hash covers, and a chain that goes on after them. With
    # -forge the nodes also compare their verdicts on those that go-zenon-v1 refuses.
    for i in range(12):
        sporks = (PRE, ALL, f"{PRE},D60,R70,E80", "none")[i % 4]
        mode = ("boundary", "random -n 100", "random -n 30")[i // 4] + f" -seed {7100 + i}"
        kinds = ("^(unhashed|stale)-", "^unhashed-")[i // 2 % 2]
        flags = f"-mode {mode} -foreign {kinds} -forge 100 -forge-kinds {kinds} -forge-end 1000000"
        yield f"foreign-{7100 + i}", f"{flags} -sporks {sporks}" + " -gossip" * (i % 2)
    # Rollbacks over such blocks, also over some that have lost their place. The README says why another
    # seed may not agree.
    stale = "^stale-send-height$"
    for mode, kinds, sporks, back in (
        ("boundary -seed 7100", "^(unhashed|stale)-", PRE, "1,100,240,290"),
        ("random -n 100 -seed 7105 -gossip", "^(unhashed|stale)-", ALL, "1,30,86,100,120,140"),
        ("random -n 200 -seed 318", stale, PRE, "1,75,100,101,150,200"),
        ("random -n 200 -seed 336", stale, PRE, "1,75,100,101,150,200"),
    ):
        name = "rollback-foreign-" + re.search(r"-seed (\d+)", mode)[1]
        yield name, f"-mode {mode} -foreign {kinds} -sporks {sporks} -rollbacks {back}"
    # Competing blocks of one height.
    for i in range(12):
        sporks = (PRE, ALL, f"{PRE},D40,R50,E60", "D2")[i // 2 % 4]
        flags = f"-mode random -n 100 -seed {7200 + i} -producer {PRODUCERS[i % 2]} -sporks {sporks}"
        yield f"rivals-{7200 + i}-{PRODUCERS[i % 2]}", f"{flags} -gossip -rivals 40" + " -pow 20" * (i >= 8)
    # With many prices, so that a momentum sometimes takes neither of two competing blocks.
    for seed, producer, sporks in ((8004, "go", f"{PRE},D40,R50,E60"), (8010, "go", f"{PRE},D2,E2"), (8013, "rust", f"{PRE},D40,R50,E60")):
        flags = f"-mode random -n 100 -seed {seed} -producer {producer} -sporks {sporks}"
        yield f"rivals-{seed}-{producer}", f"{flags} -gossip -rivals 40 -pow 50"
    # Batches and branches, some with small pools. A spork of -live is active only in some branches.
    for i in range(36):
        sporks = (PRE, ALL, f"{PRE},D30,R40,E50", "none", "D2")[i % 5]
        if i % 4 == 3:
            sporks = ("none -live A", f"{PRE} -live D", f"{PRE},D2 -live R")[i // 4 % 3]
        flags = f"-mode sync -n {3 if i % 6 == 0 else 20} -rounds 12 -seed {7300 + i} -sporks {sporks}"
        flags += " -rivals 30" * (i % 3 == 0) + " -pow 20" * (i % 4 == 0)
        if i % 2:
            flags += " -limits " + ("5,6,20,12", "3,4,8,5", "10,3,25,30")[i // 2 % 3]
        yield f"sync-{7300 + i}", flags
    # Batches of up to 444 momentums, and more momentums than can be taken back.
    yield "sync-long", f"-mode sync -n 400 -ops 1 -rounds 6 -seed 7340 -sporks {PRE}"
    # The real limits of an account, and small ones.
    for name, flags in (("dp", "D2"), ("none", "none"), ("small", "D2 -limits 5,6,20,12")):
        yield f"limits-{name}", f"-mode limits -sporks {flags}"


def known():
    """The smallest chain for every difference that was found, and the random chains that found one."""
    after = "A2,B2,H2,P2,D2,R2,E2"
    cases = [(case, after) for case in ("1.1", "1.2a", "1.2b", "1.5", "1.8")]
    cases += [("1.8", PRE), ("1.3", f"{PRE},D80"), ("edge", f"{PRE},D80")]
    for case, sporks in cases:
        for producer in PRODUCERS:
            name = f"known-{case}-{sporks}-{producer}"
            yield name, f"-mode known -case {case} -producer {producer} -sporks {sporks}"
    yield "known-1.7", f"-mode known -case 1.7 -sporks {after}"
    flags = "-mode random -n 400 -producer rust"
    yield "known-seed-1095", f"{flags} -seed 1095 -sporks A2,H2,P2,B2,D2,R2,E2"
    yield "known-seed-1095-gossip", f"{flags} -seed 1095 -sporks A2,H2,P2,B2,D2,R2,E2 -gossip"
    yield "known-seed-1148", f"{flags} -seed 1148 -sporks A2,H2,B2,L2,D2,E2"
    # After momentum 77 a block pays less than the price floor of the pool.
    flags = f"-mode random -n 400 -seed 91007 -sporks {ALL} -pow 40 -gossip"
    for producer in PRODUCERS:
        yield f"known-seed-91007-{producer}", f"{flags} -producer {producer}"


def other_reasons(name):
    """The batches of a run that both nodes treat the same, but with different reasons."""
    try:
        batches = json.loads((WORK / "runs" / name / "stats.json").read_text()).get("batches", {})
    except (OSError, json.JSONDecodeError):  # a run that was killed
        return Counter()
    reasons = Counter()
    for key, n in batches.items():
        _, verdict, go, rust = key.split("|", 3)
        if go and rust and go != rust:
            reasons[f"{verdict}: go says {go}, rust says {rust}"] += n
    return reasons


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--known", action="store_true")
    parser.add_argument("--match", default="")
    parser.add_argument("--file", type=Path)
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--timeout", type=float, default=3600, help="seconds for one chain (default 3600)")
    args = parser.parse_args()

    runs = list(known() if args.known else standard())
    if args.file:
        lines = args.file.read_text().splitlines()
        runs = [tuple(line.split(None, 1)) for line in lines if line.strip()]
    runs = [r for r in runs if re.search(args.match, r[0])]
    if args.list:
        for name, flags in runs:
            print(name, flags)
        return 0
    script = Path(__file__).resolve().with_name("run.sh")

    def start(run):
        name, flags = run
        # The driver gives up by itself when a node hangs. This is for a driver that hangs or never ends.
        code, out, err = chains.run([script, name, *flags.split()], timeout=args.timeout)
        if code is None:
            return name, flags, 2, f"stopped: no result after {args.timeout:g} seconds"
        lines = (out + err).strip().splitlines()
        return name, flags, code, lines[-1] if lines else "no output"

    diverged = errors = early = dumps = 0
    reasons = Counter()
    with Chains(args.jobs) as chains:
        for name, flags, code, last in chains.map(start, runs):
            reasons += other_reasons(name)
            if code == 0 and last.startswith("AGREE"):
                early += "ENDED EARLY" in last
                dumps += int((re.search(r"dumps=(\d+)", last) or "00")[1])
                continue
            diverged += code == 3
            errors += code != 3
            print(f"{name}: exit {code}\n  flags: {flags}\n  {last[:600]}", flush=True)
    print(f"{len(runs)} chains: {len(runs) - diverged - errors} agree, {diverged} diverged, {errors} errors")
    print(f"{dumps} states compared; {early} chains ended early, at a forged momentum that both nodes accepted")
    if reasons:
        print("batches with the same verdict for different reasons:")
        for reason, n in reasons.most_common():
            print(f"{n:6} {reason}")
    return 2 if errors or not runs else 3 if diverged else 0


if __name__ == "__main__":
    sys.exit(main())
