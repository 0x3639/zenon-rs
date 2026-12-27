#!/usr/bin/env bash
# Regenerates testdata/vectors/rpc_v1_*.json from the real go-zenon-v1 RPC server.
set -euo pipefail

EXPECTED_COMMIT="5bc3368"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_OUT="$(cd "${SCRIPT_DIR}/../.." && pwd)/testdata/vectors"

GO_ZENON_V1_DIR="${GO_ZENON_V1_DIR:-}"
MODE="generate"
OUT="${DEFAULT_OUT}"

usage() {
  cat <<EOU
Usage: $(basename "$0") [--go-zenon-v1-dir <path>] [--vet | --check-repro] [--out <dir>]

Exports go-zenon-v1 at ${EXPECTED_COMMIT} into a temporary directory with 'git archive', copies
the generator (*_test.go) into its internal/rpc and internal/node packages and runs it there. The
checkout itself is only read.

Options:
  --go-zenon-v1-dir <path>  go-zenon-v1 checkout (or set GO_ZENON_V1_DIR)
  --out <dir>               Where to write the vectors (default: ${DEFAULT_OUT})
  --vet                     Run 'go vet' over the generator instead
  --check-repro             Generate twice; fail unless both runs equal the checked-in vectors
EOU
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --go-zenon-v1-dir) GO_ZENON_V1_DIR="${2:?--go-zenon-v1-dir requires a path}"; shift 2 ;;
    --out) OUT="${2:?--out requires a directory}"; shift 2 ;;
    --vet) MODE="vet"; shift ;;
    --check-repro) MODE="check-repro"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "error: unknown argument $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [[ -z "${GO_ZENON_V1_DIR}" ]]; then
  echo "error: set GO_ZENON_V1_DIR or pass --go-zenon-v1-dir" >&2
  exit 2
fi
# The generator runs in a directory of its own.
[[ "${OUT}" == /* ]] || OUT="${PWD}/${OUT}"
COMMIT="$(git -C "${GO_ZENON_V1_DIR}" rev-parse --verify "${EXPECTED_COMMIT}^{commit}")"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rpc-oracle-v1.XXXXXX")"
trap 'rm -rf "${TMP_DIR}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive --format=tar --prefix=src/ "${COMMIT}" | tar -x -C "${TMP_DIR}"
cp "${SCRIPT_DIR}"/*_test.go "${TMP_DIR}/src/internal/rpc/"
cp "${SCRIPT_DIR}"/node/*_test.go "${TMP_DIR}/src/internal/node/"
cd "${TMP_DIR}/src"
# go-zenon-v1's releases and CI use Go 1.26. Go 1.27's encoding/json writes other bytes for text
# that is not UTF-8 and words its errors differently.
export GOTOOLCHAIN="${GOTOOLCHAIN:-go1.26.11}"
case "$(go env GOVERSION)" in
  go1.26 | go1.26.*) ;;
  *) echo "error: the vectors need Go 1.26, not $(go env GOVERSION)" >&2; exit 1 ;;
esac
export RPC_VECTORS_SOURCE="github.com/0x3639/go-zenon-v1 ${EXPECTED_COMMIT}"

generate() {
  mkdir -p "$1"
  RPC_VECTORS_OUT="$(cd "$1" && pwd)" go test -count=1 -run '^TestWriteRPC' ./internal/rpc ./internal/node
}

case "${MODE}" in
  vet)
    go vet ./internal/rpc ./internal/node
    ;;
  generate)
    generate "${OUT}"
    ;;
  check-repro)
    generate "${TMP_DIR}/run1"
    generate "${TMP_DIR}/run2"
    diff -r "${TMP_DIR}/run1" "${TMP_DIR}/run2"
    for f in "${TMP_DIR}"/run1/*.json; do
      diff "${DEFAULT_OUT}/$(basename "${f}")" "${f}"
    done
    echo "rpc-oracle-v1: checked-in vectors match two fresh runs"
    ;;
esac
