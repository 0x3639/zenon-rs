#!/usr/bin/env python3
"""Stands between the driver and rsnode and breaks its answers; selftest.py starts it as the Rust node.

EXECDIFF_REAL_RSNODE is the node behind it. EXECDIFF_FAULT is "<op> <n> <fault>": the fault hits the
n-th request <op> to this process, or with "refused-<op>" the n-th that the node behind it refuses. <n>
can be "all", a block as from a peer is a "peer-submit", and "last_blocks" for one account a "last_block".
The file EXECDIFF_FAULT_LOG gets the numbers of both processes, and a line when the fault hits.
"""
import json
import os
import subprocess
import sys
import time

op, nth, fault = os.environ["EXECDIFF_FAULT"].split()
answers = os.fdopen(os.dup(3), "w")
read, write = os.pipe()
os.dup2(write, 3)
os.close(write)
node = subprocess.Popen([os.environ["EXECDIFF_REAL_RSNODE"]], stdin=subprocess.PIPE, pass_fds=(3,))
os.close(3)
node_answers = os.fdopen(read)


def log(line):
    with open(os.environ["EXECDIFF_FAULT_LOG"], "a") as out:
        out.write(line + "\n")


log(f"started {os.getpid()} {node.pid}")


def forward(request):
    node.stdin.write(json.dumps(request).encode() + b"\n")
    node.stdin.flush()
    return json.loads(node_answers.readline())


def broken(request, answer):
    if fault == "die":
        os._exit(9)
    if fault == "hang":
        time.sleep(3600)
    if fault == "garbage":
        return "no JSON"
    if fault == "refuse":
        answer = {"ok": False, "refused": True, "err": "refused by fault_node.py"}
    elif fault == "accept":
        answer = {"ok": True, "genesis": "00" * 32}
    elif fault == "other-genesis":
        answer["genesis"] = "00" * 32
    elif fault == "short-reason":
        answer["reasons"] = [["00" * 32]]
    elif fault == "other-height":
        answer["last"][-1]["height"] += 1
    elif fault == "one-more-waits":
        answer["last"][-1]["waiting"] += 1
    elif fault == "no-waiting":
        del answer["last"][-1]["waiting"]
    elif fault == "other-hash":
        answer["last"][-1]["hash"] = "00" * 32
    elif fault == "no-last-block":
        answer["last"].pop()
    elif fault == "other-rollback":
        answer["rollback"] = answer["rollback"].replace("popped", "reset")
    elif fault == "miscount":
        answer["n"] += 1
    elif fault not in CHANGED_REQUESTS:
        change_dump(request["path"])
    return json.dumps(answer)


def change_dump(path):
    with open(path) as dump:
        lines = dump.read().splitlines(keepends=True)
    if fault == "repeat-line":
        lines.insert(1, lines[0])
    elif fault == "swap-lines":
        lines[0], lines[1] = lines[1], lines[0]
    elif fault == "drop-line":
        del lines[7]
    elif fault == "no-value":
        lines[7] = lines[7].split()[0] + "\n"
    else:
        sys.exit(f"unknown fault {fault}")
    with open(path, "w") as dump:
        dump.writelines(lines)


# Faults with which the node behind gets another request.
CHANGED_REQUESTS = {
    "late-clock": lambda request: {"t": request["t"] + 1000},
    "slot-before": lambda request: {"t": request["t"] - 10},
    "as-rpc": lambda _: {"peer": False},
    "as-peer": lambda _: {"peer": True},
}
seen = 0


def hits(kind):
    global seen
    seen += kind == op
    return kind == op and nth in ("all", str(seen))


for line in sys.stdin:
    request = json.loads(line)
    if request["op"] == "quit":
        break
    kind = "peer-submit" if request.get("peer") else request["op"]
    if len(request.get("addresses", ())) == 1:
        kind = "last_block"
    hit = hits(kind)
    if hit and fault in CHANGED_REQUESTS:
        request.update(CHANGED_REQUESTS[fault](request))
    answer = forward(request)
    hit = hit or answer.get("refused") and hits(f"refused-{kind}")
    if hit:
        log("hit")
    print(broken(request, answer) if hit else json.dumps(answer), file=answers, flush=True)
node.stdin.close()
status = node.wait()
sys.exit(7 if op == "quit" and fault == "bad-exit" else status)
