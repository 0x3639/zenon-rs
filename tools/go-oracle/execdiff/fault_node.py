#!/usr/bin/env python3
"""Stands between the driver and rsnode and breaks one answer; selftest.py starts it as the Rust node.

EXECDIFF_REAL_RSNODE is the node behind it. EXECDIFF_FAULT is "<op> <n> <fault>": the fault hits the
n-th request <op> to this process (1 is the first, 0 every one). The file EXECDIFF_FAULT_LOG gets the
numbers of both processes, and a line when the fault hits.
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


def broken_answer(request):
    if fault == "die":
        os._exit(9)
    if fault == "hang":
        time.sleep(3600)
    if fault == "garbage":
        return "no JSON"
    if fault == "refuse":
        return json.dumps({"ok": False, "refused": True, "err": "refused by fault_node.py"})
    if fault == "accept":
        return json.dumps({"ok": True})
    if fault == "late-clock":
        request["t"] += 1000
    answer = forward(request)
    if fault == "late-clock":
        pass
    elif fault == "other-genesis":
        answer["genesis"] = "00" * 32
    elif fault == "miscount":
        answer["n"] += 1
    else:
        with open(request["path"]) as dump:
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
        with open(request["path"], "w") as dump:
            dump.writelines(lines)
    return json.dumps(answer)


count = 0
for line in sys.stdin:
    request = json.loads(line)
    if request["op"] == "quit":
        break
    count += request["op"] == op
    hit = request["op"] == op and nth in ("0", str(count))
    if hit:
        log("hit")
    print(broken_answer(request) if hit else json.dumps(forward(request)), file=answers, flush=True)
node.stdin.close()
sys.exit(node.wait())
