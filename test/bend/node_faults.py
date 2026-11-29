#!/usr/bin/env python3
"""Deliberate faults for the Rust zenon-rs node, used by run.sh (step 5).

mutants.py breaks the Bend models, to show that the laws notice. This script
breaks the Rust node, to show that the comparison harness (step 4) notices:
each fault arms one check-bypass hook compiled ONLY under Cargo feature
`bend-faults` (`ZENON_BEND_FAULT=<name>`), and requires the named Rust
integration test in `zenon-node` (`--test bend_laws`) to fail with the exact
expected node-vs-model disagreement tuple `(scenario, exp_node, exp_model)`
and any required direct node-state `bend-check:` message.

Production builds NEVER enable `bend-faults`, so zero fault hooks exist in
release or default test binaries. Before running the fault-injected binary,
this script verifies feature isolation across EVERY selected fault (all 21 in
a full run) by running the default build (without `--features bend-faults`)
with `ZENON_BEND_FAULT=<name>` and `BEND_RANDOM=0`, asserting that each test
still passes cleanly and emits zero `bend-fault-armed:` markers.

    node_faults.py --list                 name<TAB>crate<TAB>description
    node_faults.py --run <out dir> [name...]
                                          run all, or the named ones; writes
                                          node-faults.log and node-faults-detail.log

Anti-staleness & thread-safety contract (PORTING.md §5.4):
  Fault hooks in `crates/zenon-vm` MUST NOT call `println!` directly from
  worker/background threads (which bypasses Rust libtest stdout capture).
  Instead, hooks record activation in a shared thread-safe set
  (`zenon_vm::bend_faults::record_armed(name)`), and the `bend_laws` test
  harness drains that set and prints `bend-fault-armed: <name>` once per armed
  fault on the main test thread inside `---- <test> stdout ----`. If a fault
  fails without arming its hook, or passes, or fails with a different trace
  than expected, this script reports STALE, MISSED, or ERROR.
"""
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))

# Catalog of 21 deliberate node faults across all 4 Bend rule suites (ledger,
# escrow, plasma, rewards). All VM, embedded, and verifier modules live under
# `crates/zenon-vm` per PORTING.md. Each entry is:
#   (name, what, crate_hint, rust_test, (scenario, exp_node, exp_model, check_re))
#
# The 13 ledger and escrow tuples are preserved verbatim from upstream
# go-zenon/dev/test/bend/node_faults.py. The 8 plasma and rewards tuples are
# pinned verbatim to the real `go run -overlay` faulted outputs and Bend 2.0.40
# model traces in testdata/vectors/bend_plasma_rewards_traces.json.
#
# All test functions in `crates/zenon-node/tests/bend_laws.rs` must be
# top-level `#[test]` functions (not nested in a submodule). Under libtest's
# `--show-output`, the harness prints structured lines on stdout:
#   bend-fault-armed: <name>
#   bend-diff: <scenario>: the node and the model disagree
#     node:  <node trace line>
#     model: <model trace line>
#   bend-check: <scenario> step <k>: <direct node state check message>
FAULTS = [
    # Rule 1: ledger (3 upstream exact tuples)
    ("overspend-accepted", "accepts a send above the balance", "zenon-vm",
     "ledger_model_matches_node",
     ("overspend",
      "AAAAA 0 800000000000 100000000000 50000000000",
      "RRRAR 1200000000000 800000000000 100000000000 50000000000",
      None)),
    ("no-received-check", "lets an account receive a send it has already received (verifier::account_block)", "zenon-vm",
     "ledger_model_matches_node",
     ("double-receive",
      "AAAAAAAAAA 2000000001400 700 100000000000 50000000000",
      "AAARARRARR 1199999999300 800000000700 100000000000 50000000000",
      None)),
    ("no-recipient-rule", "lets any account receive a send addressed to another (verifier::account_block)", "zenon-vm",
     "ledger_model_matches_node",
     ("two-receivers",
      "AAAAARAAR 1200000000000 800000000500 100000000500 50000000500",
      "AARRARARR 1199999999500 800000000500 100000000000 50000000000",
      None)),

    # Rule 2: escrow (10 upstream exact tuples: HTLC, PTLC, Stake pre/post spork, Fusion, refunds)
    ("htlc-unlock-keeps-entry", "pays an HTLC unlock and keeps the entry", "zenon-vm",
     "escrow_model_matches_htlc",
     ("unlock-twice",
      "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 1",
      "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 0",
      r"unlock-twice step 1: unlock entry 0 by 1, right preimage or signature: true: the contract's status says accepted=true, but the entry was held before: true, after: true")),
    ("htlc-expired-unlock-succeeds", "reports an expired HTLC unlock as accepted without paying", "zenon-vm",
     "escrow_model_matches_htlc",
     ("expiry-edge-reclaim",
      "AAAARA 1200000000000 800000000000 100000000000 50000000000 entries 0",
      "ARAARA 1200000000000 800000000000 100000000000 50000000000 entries 0",
      r"expiry-edge-reclaim step 1: unlock entry 0 by 1, right preimage or signature: true: the contract's status says accepted=true, but the entry was held before: true, after: true")),
    ("htlc-reclaim-before-expiry", "lets the maker reclaim an HTLC before it expires", "zenon-vm",
     "escrow_model_matches_htlc",
     ("expiry-edge-reclaim",
      "ARAAAR 1200000000000 800000000000 100000000000 50000000000 entries 0",
      "ARAARA 1200000000000 800000000000 100000000000 50000000000 entries 0",
      None)),
    ("htlc-reclaim-by-anyone", "lets any account reclaim an expired HTLC", "zenon-vm",
     "escrow_model_matches_htlc",
     ("reclaim-twice",
      "AARRRR 1200000000000 800000000000 100000000000 50000000000 entries 0",
      "ARRARR 1200000000000 800000000000 100000000000 50000000000 entries 0",
      None)),
    ("ptlc-unlock-keeps-entry", "pays a PTLC unlock and keeps the entry", "zenon-vm",
     "escrow_model_matches_ptlc",
     ("unlock-twice",
      "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 1",
      "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 0",
      r"unlock-twice step 1: unlock entry 0 by 1, right preimage or signature: true: the contract's status says accepted=true, but the entry was held before: true, after: true")),
    ("stake-cancel-keeps-amount", "pays a stake cancel and leaves the amount in the entry", "zenon-vm",
     "escrow_model_matches_stake",
     ("cancel-twice",
      "AARR 1200000000000 800000000000 100000000000 50000000000 entries 1",
      "AAAA 1200000000000 800000000000 100000000000 50000000000 entries 1",
      r"cancel-twice step 4: reclaim or cancel entry 0 by 0: accepted, and the stake is there: true, holding 5000000000, want it there and empty")),
    ("stake-cancel-twice-after-spork", "accepts a second cancel of a revoked stake after DynamicPlasmaSpork", "zenon-vm",
     "escrow_model_matches_stake_after_spork",
     ("cancel-twice",
      "AAAA 1200000000000 800000000000 100000000000 50000000000 entries 0",
      "AARR 1200000000000 800000000000 100000000000 50000000000 entries 0",
      r"cancel-twice step 5: reclaim or cancel entry 0 by 0: accepted a second cancel of an already-revoked stake \(revoke time \d+ -> \d+\)")),
    ("fusion-cancel-keeps-entry", "pays a fusion cancel and keeps the entry", "zenon-vm",
     "escrow_model_matches_fusion",
     ("cancel-twice",
      "AAAA 12010000000000 8000000000000 1000000000000 50000000000 entries 1",
      "AARR 12000000000000 8000000000000 1000000000000 50000000000 entries 0",
      r"cancel-twice step 4: reclaim or cancel entry 0 by 0: accepted, and the fusion is still there, holding 5000000000")),
    ("refund-missing", "keeps the amount of a call the contract refuses", "zenon-vm",
     "escrow_model_matches_htlc",
     ("refund-from-funds",
      "AR 1199999999300 800000000000 100000000000 50000000000 entries 1",
      "AR 1199999999500 800000000000 100000000000 50000000000 entries 1",
      r"refund-from-funds step 1: create by 0 for 1 amount 200 expiry \d+: refused, and the amount was not given back: the contract held 500 before and 700 after, and no block came back")),
    ("refund-doubled", "gives back twice the amount of a call the contract refuses", "zenon-vm",
     "escrow_model_matches_htlc",
     ("refund-from-funds",
      "AR 1199999999700 800000000000 100000000000 50000000000 entries 1",
      "AR 1199999999500 800000000000 100000000000 50000000000 entries 1",
      r"refund-from-funds step 1: create by 0 for 1 amount 200 expiry \d+: refused, and 1 block\(s\) came back carrying 400, want one carrying 200; the contract held 500 before and 300 after")),

    # Rule 3: plasma (4 exact tuples pinned verbatim to real `go run -overlay`
    # outputs in testdata/vectors/bend_plasma_rewards_traces.json)
    ("plasma-zero-accepted", "accepts a user account block with zero plasma", "zenon-vm",
     "plasma_model_matches_node",
     ("zero-plasma",
      "ARAARA 899980 0 0 fused 20000 20 0 used 0 0 0 fusions 1 pending 0 h 5 spork 0 prices 1000 1000",
      "RRAARA 899980 0 0 fused 20000 20 0 used 0 0 0 fusions 1 pending 0 h 5 spork 0 prices 1000 1000",
      None)),
    ("plasma-cancel-keeps-fused", "cancels a fusion without debiting beneficiary fused plasma", "zenon-vm",
     "plasma_model_matches_node",
     ("cancel-refuse-no-amplification",
      "RRARRARA 900000 0 0 fused 20000 100 0 used 0 20 0 fusions 0 pending 1 h 13 spork 0 prices 1000 1000",
      "RRARRARR 900000 0 0 fused 20000 0 0 used 0 0 0 fusions 0 pending 0 h 13 spork 0 prices 1000 1000",
      r"cancel-refuse-no-amplification step 6: beneficiary fused plasma after cancel = \[20000 100 0\], want \[20000 0 0\]")),
    ("plasma-post-spork-no-pow-cap", "drops the strict/post-spork PoW difficulty cap (verifier::account_block)", "zenon-vm",
     "plasma_model_matches_node",
     ("post-spork-pow-cap",
      "RAAAAARRAR 899980 0 0 fused 20000 0 20 used 0 0 0 fusions 0 pending 0 h 13 spork 1 prices 1000 1000",
      "RRAAARRRAR 899980 0 0 fused 20000 0 20 used 0 0 0 fusions 0 pending 0 h 13 spork 1 prices 1000 1000",
      None)),
    ("plasma-dp-price-skipped", "skips Dynamic Plasma multiplier validation during momentum verification (verifier::momentum)", "zenon-vm",
     "plasma_model_matches_node",
     ("dp-multiplier",
      "AAAAA 899800 0 0 fused 20000 100 100 used 0 20 0 fusions 0 pending 1 h 18 spork 1 prices 1687 1000",
      "AAARA 899800 0 0 fused 20000 100 100 used 0 20 0 fusions 0 pending 1 h 18 spork 1 prices 1687 1000",
      None)),

    # Rule 4: rewards (4 exact tuples pinned verbatim to real `go run -overlay`
    # outputs in testdata/vectors/bend_plasma_rewards_traces.json)
    ("rewards-double-claim", "lets an account claim RewardDeposit twice without deleting it", "zenon-vm",
     "rewards_model_matches_node",
     ("double-claim",
      "RAAAAAAA 2 2 2 23 16 2 1 1 32 del 49 epochs 2 2 1 2 pdeps 21085303044 21173517733 21173517733 13487726045 9349091663 1173517813 586758906 586758906 0 sdeps 0 0 0 0 0 0 0 0 0 stdeps 0 0 0 2000000000000 0 0 0 0 0 payouts 0 0 0 4026975452090 0 0 0 0 0",
      "RAAAARAR 2 2 2 23 16 2 1 1 32 del 49 epochs 2 2 1 2 pdeps 21085303044 21173517733 21173517733 0 9349091663 1173517813 586758906 586758906 0 sdeps 0 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 0 payouts 0 0 0 2013487726045 0 0 0 0 0",
      None)),
    ("rewards-revoked-earns", "pays post-revocation epoch rewards to a revoked sentinel (embedded::sentinel)", "zenon-vm",
     "rewards_model_matches_node",
     ("revoked-gets-zero",
      "RARAARRAAAAAAA 2 2 2 24 16 2 1 1 22 22 del 50 epochs 4 4 4 1 pdeps 53735866507 42303999840 42303999840 20678400000 13785600000 2304000000 1152000000 1152000000 0 0 sdeps 0 0 0 0 0 0 0 0 374400000000 187200000000 stdeps 0 0 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0 0 0",
      "RARAARRAAAAAAA 2 2 2 24 16 2 1 1 22 22 del 50 epochs 4 4 4 1 pdeps 53735866507 42303999840 42303999840 20678400000 13785600000 2304000000 1152000000 1152000000 0 0 sdeps 0 0 0 0 0 0 0 0 187200000000 0 stdeps 0 0 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0 0 0",
      None)),
    ("rewards-undelegate-keeps-del", "undelegates without deleting DelegationInfo", "zenon-vm",
     "rewards_model_matches_node",
     ("delegation-conservation",
      "AAAAAR 2 2 2 24 16 2 1 1 del 50 epochs 1 1 0 0 pdeps 10487866627 10575999960 10575999960 6854400000 4569600000 576000000 288000000 288000000 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0",
      "AARAAR 2 2 2 24 16 2 1 1 del 50 epochs 1 1 0 0 pdeps 10487866627 10575999960 10575999960 6854400000 4569600000 576000000 288000000 288000000 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0",
      None)),
    ("rewards-epoch-resettled", "allows settling an epoch before it is due or a second time", "zenon-vm",
     "rewards_model_matches_node",
     ("epoch-ratchet",
      "AAAAAAA 2 2 2 23 16 2 1 1 del 49 epochs 3 0 0 8 pdeps 0 0 0 0 0 0 0 0 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 8000000000000 0 0 0 0 payouts 0 0 0 0 0 0 0 0",
      "AAAAAAA 2 2 2 23 16 2 1 1 del 49 epochs 3 0 0 3 pdeps 0 0 0 0 0 0 0 0 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 3000000000000 0 0 0 0 payouts 0 0 0 0 0 0 0 0",
      None)),
]

DIFF_RE = re.compile(r"^bend-diff: (\S+): the node and the model disagree$")
CHECK_RE = re.compile(r"^bend-check: (.*)$")
ARMED_RE = re.compile(r"^bend-fault-armed: (\S+)$")
UNREAD_RE = re.compile(r"^bend-unreadable: .*$")
SECTION_RE = re.compile(r"^---- (\S+) stdout ----$")

STOP = {"launching": False, "pending": None, "stopping": False}


def stopped(code):
    def handler(*_):
        if STOP["stopping"]:
            return
        if STOP["launching"]:
            STOP["pending"] = code
        else:
            STOP["stopping"] = True
            sys.exit(code)
    return handler


def run_cmd(cmd, cwd, env):
    STOP["launching"] = True
    proc = subprocess.Popen(
        cmd, cwd=cwd, env=env,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, start_new_session=True,
    )
    try:
        STOP["launching"] = False
        if STOP["pending"] is not None:
            STOP["stopping"] = True
            sys.exit(STOP["pending"])
        proc.stdout_text, proc.stderr_text = proc.communicate()
    except BaseException:
        for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            signal.signal(s, signal.SIG_IGN)
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
        proc.wait()
        raise
    return proc


def build_test_binary(scratch, features=None):
    """Compile `bend_laws` test binary and return (executable_path, build_proc)."""
    cmd = [
        "cargo", "test",
        "--manifest-path", os.path.join(ROOT, "Cargo.toml"),
        "--package", "zenon-node",
        "--test", "bend_laws",
        "--no-run",
        "--message-format=json",
    ]
    if features:
        cmd.extend(["--features", features])
    env = dict(os.environ)
    env["BEND_SCRATCH"] = scratch
    proc = run_cmd(cmd, cwd=ROOT, env=env)
    if proc.returncode != 0:
        return None, proc
    exe = None
    for line in proc.stdout_text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if (
            msg.get("reason") == "compiler-artifact"
            and msg.get("target", {}).get("name") == "bend_laws"
            and msg.get("executable")
        ):
            exe = msg["executable"]
    return exe, proc


def test_stdout_block(stdout_text, test_name):
    """Extract only the `---- <test_name> stdout ----` section from libtest --show-output."""
    lines = stdout_text.splitlines()
    collecting = False
    block = []
    for line in lines:
        s = line.rstrip("\r")
        m = SECTION_RE.match(s)
        if m:
            if collecting:
                break
            if m.group(1) == test_name:
                collecting = True
            continue
        if collecting:
            if s in ("failures:", "successes:") or s.startswith("test result: "):
                break
            block.append(s)
    return "\n".join(block)


def differences(out):
    """Parse bend-diff blocks, requiring genuinely different node and model lines."""
    lines = out.split("\n")
    found = []
    for i, line in enumerate(lines):
        m = DIFF_RE.match(line.rstrip())
        if not m or i + 2 >= len(lines):
            continue
        node = re.fullmatch(r"\s+node:  (.*)", lines[i + 1].rstrip())
        model = re.fullmatch(r"\s+model: (.*)", lines[i + 2].rstrip())
        if node and model and node.group(1) != model.group(1):
            found.append((m.group(1), node.group(1), model.group(1)))
    return found


def check_lines(out):
    return [m.group(1) for m in (CHECK_RE.match(l.rstrip()) for l in out.split("\n")) if m]


def armed_faults(out):
    return {m.group(1) for m in (ARMED_RE.match(l.rstrip()) for l in out.split("\n")) if m}


def first_evidence(scoped, expect):
    """Return exact expected diff + check evidence if present, else []."""
    scenario, exp_node, exp_model, check_re = expect
    if (scenario, exp_node, exp_model) not in differences(scoped):
        return []
    found = [
        "    %s: the node and the model disagree" % scenario,
        "    node:  " + exp_node,
        "    model: " + exp_model,
    ]
    if check_re is not None:
        matches = [c for c in check_lines(scoped) if re.fullmatch(check_re, c)]
        if not matches:
            return []
        found.append("    " + matches[0][:200])
    return found


def run(out_dir, names):
    known = [f[0] for f in FAULTS]
    unknown = [n for n in names if n not in known]
    if len(set(names)) != len(names):
        sys.exit("node_faults.py: a fault is named twice")
    if unknown or len(set(known)) != len(known):
        sys.exit(
            "node_faults.py: no fault named %s" % ", ".join(unknown)
            if unknown else "node_faults.py: a fault name is used twice"
        )
    os.makedirs(out_dir, exist_ok=True)
    base = os.path.abspath(os.environ.get("BEND_SCRATCH") or os.path.join(HERE, ".scratch"))
    os.makedirs(base, exist_ok=True)
    scratch = tempfile.mkdtemp(prefix="node-faults-", dir=base)
    try:
        return run_in(out_dir, names, scratch)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def run_in(out_dir, names, scratch):
    full = os.path.join(out_dir, "node-faults-output")
    os.makedirs(full, exist_ok=True)
    log = open(os.path.join(out_dir, "node-faults.log"), "w")
    detail = open(os.path.join(out_dir, "node-faults-detail.log"), "w")

    selected = [f for f in FAULTS if not names or f[0] in names]
    if not selected:
        log.close()
        detail.close()
        sys.exit("node_faults.py: no fault was run")

    # Feature-isolation pre-check: build WITHOUT --features bend-faults and
    # confirm that EVERY selected fault (all 21 in a full run) is completely
    # ignored by the default build (passes cleanly, zero bend-fault-armed lines).
    default_bin, default_build = build_test_binary(scratch, features=None)
    if not default_bin:
        err = "ERROR    isolation: cargo test --package zenon-node --test bend_laws --no-run (default features) failed"
        print(err, flush=True)
        log.write(err + "\n")
        detail.write(default_build.stdout_text + default_build.stderr_text + "\n")
        log.close()
        detail.close()
        return 1

    for probe_name, _, _, probe_test, _ in selected:
        probe_env = dict(os.environ)
        probe_env.pop("BEND_DEPTH", None)
        probe_env["BEND_RANDOM"] = "0"
        probe_env["BEND_SCRATCH"] = scratch
        probe_env["ZENON_BEND_FAULT"] = probe_name
        probe = run_cmd(
            [default_bin, probe_test, "--exact", "--show-output", "--test-threads=1"],
            cwd=ROOT, env=probe_env,
        )
        probe_combined = probe.stdout_text + "\n" + probe.stderr_text
        probe_once = bool(re.search(r"^running 1 test$", probe.stdout_text, re.M))
        probe_ok = bool(re.search(r"^test %s \.\.\. ok$" % re.escape(probe_test), probe.stdout_text, re.M))
        probe_armed = armed_faults(probe_combined)
        if probe.returncode != 0 or not probe_once or not probe_ok or probe_armed:
            err = (
                "ERROR    isolation: default build without --features bend-faults "
                "must pass %s and ignore ZENON_BEND_FAULT=%s (rc=%d, once=%s, ok=%s, armed=%s)"
                % (probe_test, probe_name, probe.returncode, probe_once, probe_ok, sorted(probe_armed))
            )
            print(err, flush=True)
            log.write(err + "\n")
            detail.write("=== isolation pre-check (%s) ===\n%s\n" % (probe_name, probe_combined))
            log.close()
            detail.close()
            return 1

    # Build the bend_laws test binary once with --features bend-faults.
    fault_bin, fault_build = build_test_binary(scratch, features="bend-faults")
    if not fault_bin:
        err = "ERROR    build: cargo test --package zenon-node --test bend_laws --features bend-faults --no-run failed"
        print(err, flush=True)
        log.write(err + "\n")
        detail.write(fault_build.stdout_text + fault_build.stderr_text + "\n")
        log.close()
        detail.close()
        return 1

    bad = 0
    ran = 0
    for name, what, crate_hint, test, expect in selected:
        ran += 1
        scenario, exp_node, exp_model, check_re = expect
        env = dict(os.environ)
        env.pop("BEND_DEPTH", None)
        env["BEND_RANDOM"] = "0"
        env["BEND_SCRATCH"] = scratch
        env["ZENON_BEND_FAULT"] = name
        proc = run_cmd(
            [fault_bin, test, "--exact", "--show-output", "--test-threads=1"],
            cwd=ROOT, env=env,
        )
        raw_out = proc.stdout_text + "\n" + proc.stderr_text
        with open(os.path.join(full, name + ".log"), "w") as f:
            f.write(raw_out)

        scoped = test_stdout_block(proc.stdout_text, test)
        diffs = differences(scoped)
        armed = armed_faults(scoped)
        unread = [l for l in scoped.split("\n") if UNREAD_RE.match(l.rstrip())]
        ran_once = bool(re.search(r"^running 1 test$", proc.stdout_text, re.M))
        test_failed = bool(re.search(r"^test %s \.\.\. FAILED$" % re.escape(test), proc.stdout_text, re.M))
        tooling = "running the model:" in raw_out or "the model printed" in raw_out or "error: could not compile" in raw_out
        sig_crash = proc.returncode < 0 or "SIGSEGV" in raw_out or "SIGABRT" in raw_out

        exact_evidence = first_evidence(scoped, expect)

        evidence = []
        if unread:
            verdict = "ERROR   "
            bad += 1
            evidence = ["    the test could not read a call back:"] + ["    " + l[:200] for l in unread[:3]]
        elif sig_crash and not tooling:
            verdict = "ERROR   "
            bad += 1
            evidence = ["    the test binary crashed with signal/abort (exit %d)" % proc.returncode]
        elif tooling:
            verdict = "ERROR   "
            bad += 1
            evidence = ["    tooling failure while running model or cargo"]
        elif not ran_once:
            verdict = "ERROR   "
            bad += 1
            evidence = ["    expected exact single test execution (`running 1 test`) for %s" % test]
        elif name not in armed:
            verdict = "STALE   "
            bad += 1
            evidence = ["    fault hook %s was never armed inside %s stdout (missing `bend-fault-armed: %s`)" % (name, test, name)]
        elif proc.returncode != 0 and test_failed and exact_evidence:
            verdict = "caught  "
            evidence = exact_evidence
        elif proc.returncode != 0:
            verdict = "ERROR   "
            bad += 1
            evidence = [
                "    %s failed, but did not print expected exact diff for scenario %s:" % (test, scenario),
                "    want node:  " + exp_node,
                "    want model: " + exp_model,
            ]
            if check_re is not None:
                evidence.append("    want check: " + check_re)
            for sc, nl, ml in diffs[:3]:
                evidence.append("    got  %s: node=%s | model=%s" % (sc, nl, ml))
        else:
            verdict = "MISSED  "
            bad += 1

        line = "%s %s: the node %s (%s); %s fails" % (verdict, name, what, crate_hint, test)
        if verdict == "caught  " and diffs:
            line += ", %d scenarios differ" % len(diffs)
        print(line, flush=True)
        log.write(line + "\n")
        detail.write("=== %s: the node %s\n  crate  : %s\n  test   : %s -> %s\n" % (name, what, crate_hint, test, verdict.strip()))
        detail.write("\n".join(evidence) + "\n\n")

    log.close()
    detail.close()
    if ran == 0:
        sys.exit("node_faults.py: no fault was run")
    return 1 if bad else 0


def main():
    signal.signal(signal.SIGTERM, stopped(143))
    signal.signal(signal.SIGHUP, stopped(129))
    signal.signal(signal.SIGINT, stopped(130))
    if len(sys.argv) == 2 and sys.argv[1] == "--list":
        for name, what, crate_hint, *_ in FAULTS:
            print("%s\t%s\t%s" % (name, crate_hint, what))
        return 0
    if len(sys.argv) >= 3 and sys.argv[1] == "--run":
        return run(sys.argv[2], sys.argv[3:])
    sys.exit(__doc__)


if __name__ == "__main__":
    sys.exit(main())
