#!/usr/bin/env bash
# Writes the chains of crates/zenon-node/tests/v1_execution_chains.rs with the unchanged reference
# code; --check generates them again and compares. Run build.sh first.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "${HERE}/../../.." && pwd)"
WORK="${EXECDIFF_WORK:-${REPO}/target/execdiff}"
VECTORS="${REPO}/testdata/execution_chains"
OUT="${VECTORS}"
TEMPORARY=""
# The runs write into OUT, so all of them have to end before it is removed.
clean_up() {
  trap '' INT TERM HUP
  local running
  running="$(jobs -rp)"
  [[ -z "${running}" ]] || kill ${running} || true
  wait
  [[ -z "${TEMPORARY}" ]] || rm -r "${TEMPORARY}"
}
trap clean_up EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

case "${1:-}" in
  "") ;;
  --check)
    mkdir -p "${WORK}"
    TEMPORARY="$(mktemp -d "${WORK}/vectors.XXXXXX")"
    OUT="${TEMPORARY}"
    ;;
  *) echo "usage: $0 [--check]" >&2; exit 2 ;;
esac

WITHOUT_DP="A2,B2,H2,P2"
ALL_SPORKS="A2,B2,H2,P2,L2,D2,R2,E2"
make_vector() {
  local name="$1"
  shift
  # With exec the job is the driver itself and clean_up can stop it.
  export EXECDIFF_BIN="${WORK}/bin/execdiff"
  exec "${HERE}/run.sh" "vector-${name}" -gossip -vector "${OUT}/${name}" "$@"
}

mkdir -p "${OUT}"
PIDS=()
make_vector boundary_without_dp -mode boundary -sporks "${WITHOUT_DP}" & PIDS+=($!)
make_vector boundary_all_sporks -mode boundary -sporks "${ALL_SPORKS}" & PIDS+=($!)
make_vector random_without_dp -mode random -n 200 -seed 74 -sporks "${WITHOUT_DP}" & PIDS+=($!)
make_vector random_all_sporks -mode random -n 200 -seed 47 -sporks "${ALL_SPORKS}" & PIDS+=($!)
make_vector foreign_contract_blocks -mode random -n 30 -seed 348 -sporks "${WITHOUT_DP}" -foreign '^(unhashed|stale)-' & PIDS+=($!)
# Wait for all of them: none may still write when the script ends.
FAILED=0
for pid in "${PIDS[@]}"; do wait "${pid}" || FAILED=$?; done
[[ "${FAILED}" == 0 ]] || exit "${FAILED}"

if [[ "${OUT}" != "${VECTORS}" ]]; then
  diff -r "${VECTORS}" "${OUT}"
  echo "the checked-in chains match a fresh generation"
fi
