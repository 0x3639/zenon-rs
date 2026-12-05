#!/bin/sh
# Check the Bend rules of test/bend and compare them with the Rust zenon-rs node.
# How to read the result: docs/BEND_LAWS.md.
#
#   test/bend/run.sh                                    # all six steps, for every rule
#   NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh            # steps 1 to 3 only (proofs, Lean verdict, mutants)
#   BEND_MODE=native NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh  # fast native Bend for steps 1 & 3
#   BEND_MODE=docker NODE=0 FAULTS=0 DEPTH=0 test/bend/run.sh  # containerized Bend for steps 1 to 3
#   RULES=plasma test/bend/run.sh                       # steps 1 to 3 for one rule
#   OUT=dir test/bend/run.sh                            # keep the logs in dir
#   VERDICT=0 test/bend/run.sh                          # skip step 2 (Lean kernel recheck)
#   DEPTH=4 SHARDS=6 test/bend/run.sh                   # step 6 to length 4 in six processes
#
# Steps:
#   1. proofs    bend PROOF.bend --check-only must print ALL PROOFS CHECK
#   2. verdict   bend PROOF.bend --verdict: rechecked by Bend's Lean 4.34.0 BendTT kernel
#   3. mutants   each deliberate fault put into a copy of the model (mutants.py) must make
#                the proofs fail AND flip its witness from True to False
#   4. node      cargo test --package zenon-node --test bend_laws: the Bend models and the
#                real Rust chain, verifier, and VM must agree on the same blocks/actions;
#                then every layer-local Bend runner (LAYER_TESTS: arith_abi in zenon-common
#                and zenon-abi, storage_overlay, plasma_dp, pool_recency, elections_index,
#                ledger, escrow, rewards, bridge_swap, sync_reorg, selector_rpc in zenon-pillar
#                and zenon-node) must pass
#   5. faults    each of the 48 deliberate faults (all 11 suites) is written into a
#                transient hardlinked mirror of the workspace (node_faults.py: unlink +
#                fresh copy + mtime bump, never through a hardlink, working-tree SHA-256
#                checked after every fault) and must make its Bend comparison test fail with
#                the pinned evidence; crates/** contain no fault hooks
#   6. exhaust   every sequence of up to DEPTH steps from each rule's alphabet on node and model
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
BEND_VERSION="${BEND_VERSION:-2.0.40}"
BEND_MODE="${BEND_MODE:-auto}" # auto | native | docker

# Resolve native bend binary (if available).
if [ -z "${BEND_BIN:-}" ]; then
  if [ -n "${BEND_HOME:-}" ] && [ -x "$BEND_HOME/bin/bend" ]; then
    BEND_BIN="$BEND_HOME/bin/bend"
  elif [ -x "$HOME/.bend/bin/bend" ]; then
    BEND_BIN="$HOME/.bend/bin/bend"
  elif command -v bend >/dev/null 2>&1; then
    BEND_BIN="$(command -v bend)"
  else
    BEND_BIN=""
  fi
fi

# Resolve Docker images, preferring already-cached go-zenon-bend or zenon-rs-bend images.
if [ -z "${BEND_IMAGE:-}" ]; then
  if command -v docker >/dev/null 2>&1 && docker image inspect "go-zenon-bend:$BEND_VERSION" >/dev/null 2>&1; then
    IMAGE="go-zenon-bend:$BEND_VERSION"
  else
    IMAGE="zenon-rs-bend:$BEND_VERSION"
  fi
else
  IMAGE="$BEND_IMAGE"
fi
if [ -z "${BEND_VERDICT_IMAGE:-}" ]; then
  if command -v docker >/dev/null 2>&1 && docker image inspect "$IMAGE-verdict" >/dev/null 2>&1; then
    VIMAGE="$IMAGE-verdict"
  elif command -v docker >/dev/null 2>&1 && docker image inspect "go-zenon-bend:$BEND_VERSION-verdict" >/dev/null 2>&1; then
    VIMAGE="go-zenon-bend:$BEND_VERSION-verdict"
  else
    VIMAGE="$IMAGE-verdict"
  fi
else
  VIMAGE="$BEND_VERDICT_IMAGE"
fi

case "$BEND_MODE" in
  auto)
    if [ -n "$BEND_BIN" ]; then USE_NATIVE=1; else USE_NATIVE=0; fi
    ;;
  native)
    [ -n "$BEND_BIN" ] || { echo "FAIL: BEND_MODE=native requested, but no native bend binary found (set BEND_BIN)" >&2; exit 1; }
    USE_NATIVE=1
    ;;
  docker)
    USE_NATIVE=0
    ;;
  *)
    echo "BEND_MODE must be auto, native, or docker (got $BEND_MODE)" >&2
    exit 1
    ;;
esac

VERDICT="${VERDICT:-1}"
# All eleven rules have complete witnesses in witness.bend (step 3).
WITNESSED="ledger escrow plasma rewards arith_abi storage_overlay pool_recency elections_index bridge_swap sync_reorg selector_rpc"
# Expected top-level Rust integration tests in crates/zenon-node/tests/bend_laws.rs (steps 4 & 6).
NODE_TESTS="ledger_model_matches_node replacement_spends_once rollback_keeps_total escrow_model_matches_htlc escrow_model_matches_ptlc escrow_model_matches_stake escrow_model_matches_stake_after_spork escrow_model_matches_fusion plasma_model_matches_node rewards_model_matches_node"
# Layer-local Bend trace runners (step 4): <package>:<test binary>.
LAYER_TESTS="zenon-common:bend_arith_abi zenon-abi:bend_arith_abi zenon-store:bend_storage_overlay zenon-pow:bend_plasma_dp zenon-chain:bend_pool_recency zenon-consensus:bend_elections_index zenon-vm:bend_ledger zenon-vm:bend_escrow zenon-vm:bend_rewards zenon-vm:bend_bridge_swap zenon-protocol:bend_sync_reorg zenon-pillar:bend_selector_rpc zenon-node:bend_selector_rpc"
# Exhaustive tests: <rust_test_name>:<alphabet_len>:<extra_depth>:<tag_prefix>
EXHAUSTIVE_TESTS="exhaustive_ledger:11:0:x exhaustive_ledger_after_send:11:0:y exhaustive_htlc:9:0:x exhaustive_ptlc:9:0:x exhaustive_stake:6:1:x exhaustive_fusion:6:1:x exhaustive_plasma:8:0:x exhaustive_rewards:8:0:x"

RULES="${RULES:-ledger escrow plasma rewards arith_abi storage_overlay pool_recency elections_index bridge_swap sync_reorg selector_rpc}"
# Deduplicate rules while preserving order.
RULES="$(printf '%s\n' $RULES | awk '!seen[$0]++' | tr '\n' ' ')"
SCRATCH="$HERE/.scratch"
OUT="${OUT:-$SCRATCH/out}"
mkdir -p "$OUT" "$SCRATCH"
RUN="$(mktemp -d "$SCRATCH/run.XXXXXX")"
pids=""
trap finish EXIT

active=""; launching=0; pending=0
stop_all() {
  if [ "$launching" = 1 ]; then pending=1; return 0; fi
  trap "" INT TERM HUP
  stop_active
  exit 130
}
finish() {
  status=$?
  trap "" INT TERM HUP
  [ -z "$(echo $active)" ] || stop_active
  rm -rf "$RUN" || true
  exit "$status"
}
stop_active() {
  tries=0
  while [ "$tries" -lt 50 ]; do
    left=0
    for p in $active; do
      kill -TERM "-$p" 2>/dev/null || kill -TERM -- "-$p" 2>/dev/null || kill -TERM "$p" 2>/dev/null || true
      kill -0 "$p" 2>/dev/null && left=1
    done
    [ "$left" = 1 ] || break
    tries=$((tries + 1)); python3 -c 'import time; time.sleep(0.1)'
  done
  wait 2>/dev/null || true
}
trap stop_all INT TERM HUP

GROUP='import os, sys
os.setsid()
if os.environ.pop("BEND_MERGE", None):
    os.dup2(1, 2)
os.execvp(sys.argv[1], sys.argv[1:])'
merge=0
ingroup() {
  launching=1
  if [ "$merge" = 1 ]; then BEND_MERGE=1 python3 -c "$GROUP" "$@" < /dev/null & last=$!
  else python3 -c "$GROUP" "$@" < /dev/null & last=$!; fi
  merge=0
  active="$active $last"
  launching=0
  [ "$pending" = 0 ] || stop_all
}
done_with() { rest=""; for p in $active; do [ "$p" = "$1" ] || rest="$rest $p"; done; active="$rest"; }
await() { ingroup "$@"; mine=$last; rc=0; wait "$mine" || rc=$?; done_with "$mine"; return "$rc"; }

export BEND_SCRATCH="$RUN"
export BEND_IMAGE="$IMAGE"
export BEND_MODE="$BEND_MODE"
[ -z "$BEND_BIN" ] || export BEND_BIN="$BEND_BIN"
OUT="$(cd "$OUT" && pwd)"
fail=0

say() { printf '%s\n' "$1"; }

# Run Bend in a directory: uses native binary when USE_NATIVE=1, else Docker.
bend_run() { # bend_run <dir> <args...>
  dir="$1"; shift
  if [ "$USE_NATIVE" = 1 ]; then
    merge=1; await env BEND_NO_TELEMETRY=1 sh -c 'cd "$1" && shift && exec "$@"' _ "$dir" "$BEND_BIN" "$@"
  else
    merge=1; await docker run --rm --network none -v "$dir":/work:ro "$IMAGE" "$@"
  fi
}

# Run Bend --verdict: always uses the pinned Lean 4.34.0 verdict Docker image
# ($VIMAGE), unless BEND_VERDICT_ALLOW_HOST_LEAN=1 AND host lean is 4.34.0.
bend_verdict() { # bend_verdict <dir> <args...>
  dir="$1"; shift
  if [ "$USE_NATIVE" = 1 ] && [ "${BEND_VERDICT_ALLOW_HOST_LEAN:-0}" = 1 ] && command -v lean >/dev/null 2>&1 && lean --version 2>/dev/null | grep -q '4\.34\.0'; then
    merge=1; await env BEND_NO_TELEMETRY=1 sh -c 'cd "$1" && shift && exec "$@"' _ "$dir" "$BEND_BIN" "$@"
  else
    docker image inspect "$VIMAGE" >/dev/null 2>&1 || {
      docker image inspect "$IMAGE" >/dev/null 2>&1 || docker build -t "$IMAGE" --build-arg BEND_VERSION="$BEND_VERSION" "$HERE"
      docker build -t "$VIMAGE" --build-arg BASE="$IMAGE" -f "$HERE/Dockerfile.verdict" "$HERE"
    }
    merge=1; await docker run --rm --network none -v "$dir":/work:ro "$VIMAGE" "$@"
  fi
}

# Build crates/zenon-node/tests/bend_laws.rs once and cache its binary path in $RUN/bend_laws.bin.
ensure_bend_laws_bin() {
  if [ -f "$RUN/bend_laws.bin.status" ]; then
    [ "$(cat "$RUN/bend_laws.bin.status")" = 0 ] && return 0 || return 1
  fi
  if await cargo test --manifest-path "$ROOT/Cargo.toml" --package zenon-node --test bend_laws --no-run --message-format=json > "$RUN/build.json" 2> "$RUN/build.err"; then
    bin_path="$(python3 - "$RUN/build.json" <<'PY'
import json, sys
exe = ""
for line in open(sys.argv[1]):
    line = line.strip()
    if not line.startswith("{"):
        continue
    try:
        msg = json.loads(line)
    except ValueError:
        continue
    if msg.get("reason") == "compiler-artifact" and msg.get("target", {}).get("name") == "bend_laws" and msg.get("executable"):
        exe = msg["executable"]
if exe:
    print(exe)
    sys.exit(0)
sys.exit(1)
PY
)" || bin_path=""
    if [ -n "$bin_path" ] && [ -x "$bin_path" ]; then
      printf '%s\n' "$bin_path" > "$RUN/bend_laws.bin"
      echo 0 > "$RUN/bend_laws.bin.status"
      return 0
    fi
  fi
  echo 1 > "$RUN/bend_laws.bin.status"
  return 1
}

# List top-level tests compiled into the bend_laws binary.
tests_in_bin() {
  bin="$1"
  if [ ! -f "$RUN/list.status" ]; then
    if await "$bin" --list > "$RUN/list.txt" 2> "$RUN/list.err"; then
      echo 0 > "$RUN/list.status"
    else
      echo 1 > "$RUN/list.status"
      cat "$RUN/list.err" >&2
    fi
  fi
  if [ "$(cat "$RUN/list.status")" = 0 ]; then
    sed -n 's/^\([A-Za-z0-9_]*\): test$/\1/p' "$RUN/list.txt" | sort
  else
    echo "(the listing failed)"
  fi
}

passed_in_libtest() { sed -n 's/^test \([A-Za-z0-9_]*\) \.\.\. ok$/\1/p' "$1" | sort -u; }

if [ "$USE_NATIVE" = 0 ]; then
  docker image inspect "$IMAGE" >/dev/null 2>&1 || docker build -t "$IMAGE" --build-arg BEND_VERSION="$BEND_VERSION" "$HERE"
fi

commit_sha="$(git -C "$ROOT" rev-parse --verify HEAD 2>/dev/null || echo '(uncommitted)')"
echo "commit  $commit_sha"
bend_run "$HERE" version > "$RUN/version.txt" || true
got_ver="$(tr -d '\r' < "$RUN/version.txt" | head -n 1)"
if [ "$USE_NATIVE" = 1 ]; then
  echo "bend    $got_ver  native $BEND_BIN"
else
  echo "bend    $got_ver  image $(docker image inspect -f '{{.Id}}' "$IMAGE")"
fi
if [ "$got_ver" != "bend $BEND_VERSION" ]; then
  echo "FAIL: expected 'bend $BEND_VERSION', got '$got_ver' (BEND_MODE=$BEND_MODE)" >&2
  exit 1
fi
for rule in $RULES; do echo "laws    $(grep -c '^law ' "$HERE/$rule/LAWS.bend") in $rule/LAWS.bend"; done

echo
echo "== 1. proofs"
: > "$OUT/proofs.log"
for rule in $RULES; do
  if bend_run "$HERE" "$rule/PROOF.bend" --check-only > "$RUN/proofs.txt"; then ended=0; else ended=$?; fi
  res="$(cat "$RUN/proofs.txt")"
  [ "$ended" = 0 ] || { echo "FAIL: proofs of $rule (the checker ended with status $ended)"; fail=1; }
  say "$rule: $res" | tee -a "$OUT/proofs.log"
  say "$res" | grep -q '^ALL PROOFS CHECK' || { echo "FAIL: proofs of $rule"; fail=1; }
done

echo
echo "== 2. verdict"
: > "$OUT/verdict.log"
if [ "$VERDICT" = 0 ]; then
  echo "skipped (VERDICT=0)" | tee "$OUT/verdict.log"
else
  bend_verdict "$HERE" version > "$RUN/verdict-version.txt" || true
  got_vver="$(tr -d '\r' < "$RUN/verdict-version.txt" | head -n 1)"
  if [ "$got_vver" != "bend $BEND_VERSION" ]; then
    echo "FAIL: verdict expected 'bend $BEND_VERSION', got '$got_vver' (VIMAGE=$VIMAGE)" >&2
    exit 1
  fi
  for rule in $RULES; do
    if bend_verdict "$HERE" "$rule/PROOF.bend" --verdict > "$RUN/verdict.txt"; then ended=0; else ended=$?; fi
    res="$(cat "$RUN/verdict.txt")"
    [ "$ended" = 0 ] || { echo "FAIL: verdict of $rule (the checker ended with status $ended)"; fail=1; }
    say "$rule: $res" | tee -a "$OUT/verdict.log"
    say "$res" | grep -q '^ALL PROOFS CHECK' || { echo "FAIL: verdict of $rule"; fail=1; }
  done
fi

echo
echo "== 3. mutants"
S3="$RUN/step3"; mkdir "$S3"
: > "$S3/mutants.log"; : > "$S3/mutants-detail.log"
listed=0
for rule in $RULES; do
  list="$S3/list.tsv"
  if ! python3 "$HERE/mutants.py" --list "$rule" > "$list" || [ ! -s "$list" ]; then
    say "MISSED   $rule: its mutants could not be listed, or it has none" | tee -a "$S3/mutants.log"
    fail=1
    continue
  fi
  mode=proofs-only
  case " $WITNESSED " in *" $rule "*) mode=witnessed;; esac
  if [ "$mode" = proofs-only ] && [ -f "$HERE/$rule/witness.bend" ]; then mode=unnamed; fi
  model="$S3/model.txt"; : > "$model"; rm -f "$S3/model.ok"
  if [ "$mode" = witnessed ]; then
    if [ ! -f "$HERE/$rule/witness.bend" ]; then
      say "$rule/witness.bend is missing" > "$model"
    elif bend_run "$HERE" "$rule/witness.bend" > "$model"; then
      : > "$S3/model.ok"
    fi
    [ -f "$S3/model.ok" ] || { say "=== $rule: witness.bend did not run on the model"; cat "$model"; say ""; } >> "$S3/mutants-detail.log"
  fi
  while IFS="$(printf '\t')" read -r name what || [ -n "$name" ]; do
    listed=$((listed+1))
    d="$S3/m$listed"; mkdir -p "$d/work"
    say "$mode" > "$d/mode"; cp "$model" "$d/model.txt"; [ ! -f "$S3/model.ok" ] || : > "$d/model.ok"
    : > "$d/proofs.txt"; : > "$d/witness.txt"
    copied=1
    for src in "$HERE"/*/LAWS.bend; do r="$(basename "$(dirname "$src")")"; mkdir -p "$d/work/$r" && cp "$HERE/$r"/*.bend "$d/work/$r/" 2>> "$d/proofs.txt" || copied=0; done
    chmod -R a+rX "$d/work" || copied=0
    if [ "$copied" = 1 ] && python3 "$HERE/mutants.py" --apply "$rule" "$name" "$d/work" > "$d/proofs.txt" 2>&1; then
      : > "$d/applied"
      bend_run "$d/work" "$rule/PROOF.bend" --check-only > "$d/proofs.txt" || true
      if [ "$mode" = witnessed ] && bend_run "$d/work" "$rule/witness.bend" > "$d/witness.txt"; then : > "$d/witness.ok"; fi
    fi
    if line="$(python3 "$HERE/mutants.py" --judge "$rule" "$name" "$d")"; then :; else fail=1; fi
    case "$line" in "caught   $rule/$name: "*) ;; "MISSED   $rule/$name: "*) fail=1;; *) line="MISSED   $rule/$name: no verdict could be made"; fail=1;; esac
    say "$line"; say "$line" >> "$S3/mutants.log"
    { say "=== $rule/$name: $what"
      (cd "$d/work" && diff "$HERE/$rule" "$rule" | grep '^[<>]' | sed 's/^</  model :/; s/^>/  mutant:/') || true
      cat "$d/proofs.txt" || true
      if [ "$mode" = witnessed ]; then say "witness output on the model:"; cat "$d/model.txt" || true; say "witness output with the mutant:"; cat "$d/witness.txt" || true; fi
      say ""; } >> "$S3/mutants-detail.log"
    rm -rf "$d"
  done < "$list"
done
lines="$(grep -c '' "$S3/mutants.log" || true)"; caught="$(grep -c '^caught   ' "$S3/mutants.log" || true)"
for f in mutants.log mutants-detail.log; do
  if cp "$S3/$f" "$OUT/.$f.$$" && mv -f "$OUT/.$f.$$" "$OUT/$f"; then :; else echo "FAIL: mutants ($f could not be written to $OUT)"; fail=1; fi
done
rm -rf "$S3"
if [ "$listed" = 0 ] || [ "$lines" != "$listed" ] || [ "$caught" != "$listed" ]; then echo "FAIL: mutants ($caught caught of $listed listed, $lines lines)"; fail=1; fi

echo
echo "== 4. node"
if [ "${NODE:-1}" = 0 ]; then
  echo "skipped (NODE=0)" | tee "$OUT/node.log"
elif ! ensure_bend_laws_bin; then
  cat "$RUN/build.err" > "$OUT/node.log" 2>/dev/null || true
  cat "$OUT/node.log"
  echo "FAIL: node (build of bend_laws failed)"
  fail=1
else
  BEND_LAWS_BIN="$(cat "$RUN/bend_laws.bin")"
  merge=1
  if await "$BEND_LAWS_BIN" --exact $NODE_TESTS --show-output --test-threads=1 > "$RUN/node-full.log"; then
    cp "$RUN/node-full.log" "$OUT/node.log"
    grep -E '^(test |test result:|bend-)' "$OUT/node.log" || true
    tests_in_bin "$BEND_LAWS_BIN" > /dev/null
    have="$(tests_in_bin "$BEND_LAWS_BIN" | grep -v '^exhaustive_' | tr '\n' ' ')"
    want="$(printf '%s\n' $NODE_TESTS | sort | tr '\n' ' ')"
    [ -n "$have" ] && [ "$have" = "$want" ] || { echo "FAIL: node (tests in bend_laws are: $have; run.sh expects: $want)"; fail=1; }
    ran="$(passed_in_libtest "$RUN/node-full.log" | tr '\n' ' ')"
    [ "$ran" = "$want" ] || { echo "FAIL: node (passed: $ran; run.sh expects: $want)"; fail=1; }
  else
    cp "$RUN/node-full.log" "$OUT/node.log"; cat "$OUT/node.log"; echo "FAIL: node"; fail=1
  fi
fi
if [ "${NODE:-1}" != 0 ]; then
  layer_ok=0; layer_n=0
  for spec in $LAYER_TESTS; do
    pkg="${spec%%:*}"; bin="${spec#*:}"; layer_n=$((layer_n + 1))
    merge=1
    if await cargo test --locked --manifest-path "$ROOT/Cargo.toml" --package "$pkg" --test "$bin" > "$RUN/layer.log"; then
      summary="$(grep -E '^test result:' "$RUN/layer.log" | tail -1)"
      case "$summary" in
        "test result: ok. 0 passed;"*) echo "FAIL: node ($pkg --test $bin ran no test)"; fail=1 ;;
        "test result: ok."*) layer_ok=$((layer_ok + 1)); echo "layer   $pkg --test $bin: $summary" ;;
        *) echo "FAIL: node ($pkg --test $bin: no test result)"; fail=1 ;;
      esac
    else
      echo "FAIL: node ($pkg --test $bin)"; fail=1
    fi
    { echo "=== $pkg --test $bin"; cat "$RUN/layer.log"; } >> "$OUT/node.log"
  done
  [ "$layer_ok" = "$layer_n" ] || { echo "FAIL: node ($layer_ok of $layer_n layer-local Bend runners passed)"; fail=1; }
fi

echo
echo "== 5. node faults"
if [ "${FAULTS:-1}" = 0 ]; then
  echo "skipped (FAULTS=0)" | tee "$OUT/node-faults.log"
else
  rm -f "$OUT/node-faults.log"
  python3 "$HERE/node_faults.py" --check || { echo "FAIL: node faults (the fault catalog does not match the working tree)"; fail=1; }
  await python3 "$HERE/node_faults.py" --run "$OUT" || { echo "FAIL: node faults"; fail=1; }
  if python3 "$HERE/node_faults.py" --list > "$RUN/faults.tsv" && [ -s "$RUN/faults.tsv" ]; then
    cut -f1 "$RUN/faults.tsv" | sort > "$RUN/faults.want"
    touch "$OUT/node-faults.log"
    sed -n 's/^caught   \([a-z0-9-]*\) \[[a-z_]*\]: .*/\1/p' "$OUT/node-faults.log" | sort > "$RUN/faults.have"
    verdicts="$(grep -c -E '^(caught|MISSED|STALE|ERROR) ' "$OUT/node-faults.log" || true)"
    if ! cmp -s "$RUN/faults.have" "$RUN/faults.want" || [ "$verdicts" != "$(grep -c '' "$RUN/faults.want")" ]; then
      echo "FAIL: node faults (caught: $(tr '\n' ' ' < "$RUN/faults.have"); the faults are: $(tr '\n' ' ' < "$RUN/faults.want"); verdict lines in the log: $verdicts)"; fail=1
    fi
  else
    echo "FAIL: node faults (the faults could not be listed)"; fail=1
  fi
fi

echo
echo "== 6. exhaustive"
DEPTH="${DEPTH:-2}"; SHARDS="${SHARDS:-1}"
for v in "$DEPTH" "$SHARDS"; do
  case "$v" in ""|*[!0-9]*|???*|0?*) echo "DEPTH and SHARDS must be whole numbers below 100, written without a leading zero"; exit 1;; esac
done
if [ "$DEPTH" != 0 ] && [ "$SHARDS" -lt 1 ]; then echo "SHARDS must be at least 1"; exit 1; fi
if [ "$DEPTH" = 0 ]; then
  echo "skipped (DEPTH=0)" | tee "$OUT/exhaustive.log"
elif ! ensure_bend_laws_bin; then
  cat "$RUN/build.err" > "$OUT/exhaustive.log" 2>/dev/null || true
  cat "$OUT/exhaustive.log"
  echo "FAIL: exhaustive (build of bend_laws failed)"
  fail=1
else
  BEND_LAWS_BIN="$(cat "$RUN/bend_laws.bin")"
  EXHAUSTIVE_NAMES="$(printf '%s\n' $EXHAUSTIVE_TESTS | cut -d: -f1 | tr '\n' ' ')"
  i=0; pids=""
  while [ "$i" -lt "$SHARDS" ]; do
    merge=1; ingroup env BEND_DEPTH="$DEPTH" BEND_SHARD="$i/$SHARDS" "$BEND_LAWS_BIN" --exact $EXHAUSTIVE_NAMES --show-output --test-threads=1 > "$RUN/exhaustive-$i.log"
    pids="$pids $last"
    i=$((i + 1))
  done
  shards_ok=1; started=0
  for pid in $pids; do
    rc=0
    wait "$pid" || rc=$?
    done_with "$pid"
    echo "exit $rc" >> "$RUN/exhaustive-$started.log"
    [ "$rc" = 0 ] || shards_ok=0
    started=$((started + 1))
  done
  [ "$started" = "$SHARDS" ] || { echo "started $started of $SHARDS shards"; shards_ok=0; }
  : > "$OUT/exhaustive.log"
  i=0
  while [ "$i" -lt "$SHARDS" ]; do
    grep -E '^(test |test result:|exit )|---- .* stdout ----|exhaustive: test=|bend-diff:|  node:  |  model: ' "$RUN/exhaustive-$i.log" | sed "s/^/shard $i: /" >> "$OUT/exhaustive.log"
    tail -1 "$RUN/exhaustive-$i.log" | grep -q '^exit 0$' || shards_ok=0
    i=$((i + 1))
  done
  tests_in_bin "$BEND_LAWS_BIN" > /dev/null
  have="$(tests_in_bin "$BEND_LAWS_BIN" | grep '^exhaustive_' | tr '\n' ' ')"
  cat > "$RUN/summary.py" <<'PY'
import hashlib, itertools, re, sys
run, shards, depth, in_source = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4].split()
want = {}
for spec in sys.argv[5:]:
    name, steps, extra, tag = spec.split(":")
    want[name] = (int(steps), depth + int(extra), tag)

def digest(steps, d, shard, of, tag):
    h, count, first = hashlib.sha256(), 0, True
    for length in range(1, d + 1):
        for seq in itertools.product(range(steps), repeat=length):
            if count % of == shard:
                h.update((("" if first else "\n") + tag + "-" + ".".join(map(str, seq))).encode())
                first = False
            count += 1
    return h.hexdigest()

bad = []
if sorted(in_source) != sorted(want):
    bad.append("the exhaustive tests in bend_laws are %s; run.sh expects %s" % (" ".join(sorted(in_source)), " ".join(sorted(want))))
REPORT = re.compile(r"^exhaustive: test=(\w+) shard=(\d+)/(\d+) depth=(\d+) steps=(\d+) compared=(\d+) names=([0-9a-f]{64}) different=(\d+)$")
SECTION = re.compile(r"^---- (\S+) stdout ----$")
seen = {}
passed = set()
for i in range(shards):
    line = ""
    cur_section = None
    for line in open("%s/exhaustive-%d.log" % (run, i), errors="replace", newline=""):
        s = line.rstrip("\r\n")
        sm = SECTION.match(s)
        if sm:
            cur_section = sm.group(1)
            continue
        if s in ("failures:", "successes:") or s.startswith("test result: "):
            cur_section = None
        m = REPORT.match(s)
        if m:
            name, shard, of = m.group(1), int(m.group(2)), int(m.group(3))
            if cur_section != name:
                bad.append("%s report appeared in section %r in shard %d" % (name, cur_section, i))
            elif shard != i or of != shards:
                bad.append("%s reports shard %d/%d in shard %d of %d" % (name, shard, of, i, shards))
            elif name not in want:
                bad.append("%s reports in shard %d but is not expected" % (name, i))
            elif (name, i) in seen:
                bad.append("%s reports twice in shard %d" % (name, i))
            else:
                seen[(name, i)] = (int(m.group(4)), int(m.group(5)), int(m.group(6)), m.group(7), int(m.group(8)))
        if re.match(r"^test \S+ \.\.\. FAILED$", s):
            bad.append("a test failed in shard %d: %s" % (i, s[:120]))
        m = re.match(r"^test (\S+) \.\.\. ok$", s)
        if m:
            passed.add((m.group(1), i))
            if m.group(1) not in want:
                bad.append("%s passed in shard %d but is not expected" % (m.group(1), i))
    if line != "exit 0\n":
        bad.append("shard %d did not end with exit 0" % i)
rows, cheap = [], True
for name in want:
    steps, d, tag = want[name]
    total = sum(steps ** k for k in range(1, d + 1))
    compared = different = 0
    problem = ""
    for i in range(shards):
        count = total // shards + (1 if i < total % shards else 0)
        r = seen.get((name, i))
        if r is None or (name, i) not in passed:
            problem = "did not run and pass in shard %d" % i
        elif r[0] != d or r[1] != steps:
            problem = "shard %d ran to length %d from %d steps, want %d from %d" % (i, r[0], r[1], d, steps)
        elif r[2] != count:
            problem = "shard %d compared %d sequences, and its share of %d is %d" % (i, r[2], total, count)
        if problem:
            break
        compared += r[2]; different += r[4]
    if not problem and different:
        problem = "FAIL"
    cheap = cheap and not problem
    rows.append([name, steps, d, tag, total, compared, different, problem])
cheap = cheap and not bad
for name, steps, d, tag, total, compared, different, problem in rows:
    if cheap:
        for i in range(shards):
            if seen[(name, i)][3] != digest(steps, d, i, shards, tag):
                problem = "shard %d compared %d sequences, but not the ones of its share" % (i, seen[(name, i)][2])
                break
    if problem:
        bad.append("%s: %s" % (name, problem))
    print("%-30s every sequence of up to %d of %d steps: %6d of %d compared, %d different  %s" % (name, d, steps, compared, total, different, problem or ("PASS" if cheap else "not checked further")))
for b in bad:
    print("FAIL: exhaustive (%s)" % b)
if bad or not want:
    sys.exit(1)
print("exhaustive: checked %d tests in %d shards" % (len(want), shards))
PY
  if await python3 "$RUN/summary.py" "$RUN" "$SHARDS" "$DEPTH" "$have" $EXHAUSTIVE_TESTS > "$RUN/summary.txt" 2> "$RUN/summary.err"; then summary_ok=1; else summary_ok=0; fi
  cat "$RUN/summary.txt"; cat "$RUN/summary.err" >&2
  { echo "summary:"; cat "$RUN/summary.txt" "$RUN/summary.err"; } >> "$OUT/exhaustive.log"
  [ "$summary_ok" = 1 ] && [ "$(tail -1 "$RUN/summary.txt")" = "exhaustive: checked $(printf '%s\n' $EXHAUSTIVE_TESTS | grep -c '') tests in $SHARDS shards" ] || shards_ok=0
  if [ "$shards_ok" = 0 ] || grep -q -E '^shard [0-9]+: (test .* FAILED|exit [1-9])' "$OUT/exhaustive.log"; then echo "FAIL: exhaustive"; fail=1; fi
fi

echo
if [ "$fail" = 0 ]; then echo "PASS  logs in $OUT"; else echo "FAIL  logs in $OUT"; fi
exit "$fail"
