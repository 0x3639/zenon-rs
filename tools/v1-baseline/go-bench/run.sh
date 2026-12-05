#!/usr/bin/env bash
set -euo pipefail

EXPECTED_COMMIT="175f30560fa7347880f0c98cabb1ad27ba849f06"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
DEFAULT_OUT="${REPO_ROOT}/test/.scratch/v1-baseline"

GO_ZENON_DIR="${GO_ZENON_DIR:-}"
CMD=""
PASS_ARGS=()

usage() {
  cat <<EOF
Usage: $(basename "$0") [--go-zenon-dir <path>] <extract-mainnet | gen-dense | tier1 | tier2 | vet> [-- <args>]

Runs the Commit-0 Go baseline harnesses against a local read-only checkout of
github.com/zenon-network/go-zenon (dev @ ${EXPECTED_COMMIT}) via a temporary
GOWORK file without mutating go.mod, go.sum, or the go-zenon checkout.

Environment:
  GO_ZENON_DIR       Path to go-zenon/dev checkout @ ${EXPECTED_COMMIT}
  MAINNET_NOM_DIR    Path to read-only mainnet nom LevelDB (for extract-mainnet)
  ZENON_BASELINE_DIR Output/archive directory (default: ${DEFAULT_OUT})
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --go-zenon-dir)
      GO_ZENON_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      PASS_ARGS+=("$@")
      break
      ;;
    extract-mainnet|gen-dense|tier1|tier2|vet)
      if [[ -z "${CMD}" ]]; then
        CMD="$1"
        shift
      else
        PASS_ARGS+=("$1")
        shift
      fi
      ;;
    *)
      PASS_ARGS+=("$1")
      shift
      ;;
  esac
done

if [[ -z "${CMD}" ]]; then
  usage >&2
  exit 2
fi

if [[ -z "${GO_ZENON_DIR}" ]]; then
  echo "error: set GO_ZENON_DIR or pass --go-zenon-dir <path to go-zenon@${EXPECTED_COMMIT}>" >&2
  exit 2
fi
GO_ZENON_DIR="$(cd "${GO_ZENON_DIR}" && pwd)"

ACTUAL_COMMIT=""
if [[ -f "${GO_ZENON_DIR}/.upstream-dev-commit" ]]; then
  ACTUAL_COMMIT="$(tr -d '[:space:]' < "${GO_ZENON_DIR}/.upstream-dev-commit")"
elif command -v git >/dev/null 2>&1 && git -C "${GO_ZENON_DIR}" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  ACTUAL_COMMIT="$(git -C "${GO_ZENON_DIR}" rev-parse HEAD)"
fi
if [[ "${ACTUAL_COMMIT}" != "${EXPECTED_COMMIT}" ]]; then
  echo "error: go-zenon commit mismatch in ${GO_ZENON_DIR}: got ${ACTUAL_COMMIT:-unknown}, expected ${EXPECTED_COMMIT}" >&2
  exit 2
fi

GO_BIN="${GO_BIN:-$(command -v go)}"
OUT_DIR="${ZENON_BASELINE_DIR:-${DEFAULT_OUT}}"
mkdir -p "${OUT_DIR}"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zenon-v1-baseline.XXXXXX")"
trap 'rm -rf "${TMP_DIR}"' EXIT

WORK_FILE="${TMP_DIR}/go.work"
cat > "${WORK_FILE}" <<EOF
go 1.26.0

use (
	${SCRIPT_DIR}
)

replace github.com/zenon-network/go-zenon => ${GO_ZENON_DIR}
EOF

export GOTOOLCHAIN="${GOTOOLCHAIN:-local}"
export GOWORK="${WORK_FILE}"

cd "${SCRIPT_DIR}"
case "${CMD}" in
  vet)
    "${GO_BIN}" vet ./...
    ;;
  extract-mainnet)
    "${GO_BIN}" run ./cmd/extract-mainnet -out "${OUT_DIR}" ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    ;;
  gen-dense)
    "${GO_BIN}" run ./cmd/gen-dense -out "${OUT_DIR}/dense_stress_archive.bin" ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    ;;
  tier1)
    "${GO_BIN}" test -bench=. -benchmem -benchtime=300ms -run=^$ . ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    ;;
  tier2)
    "${GO_BIN}" run ./cmd/replay-go -alphanet "${OUT_DIR}/alphanet_archive.bin" -dense "${OUT_DIR}/dense_stress_archive.bin" ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    ;;
esac
