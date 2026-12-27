#!/usr/bin/env bash
set -euo pipefail

EXPECTED_COMMIT="175f30560fa7347880f0c98cabb1ad27ba849f06"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
DEFAULT_OUT="${REPO_ROOT}/testdata/vectors"

GO_ZENON_DIR="${GO_ZENON_DIR:-}"
MODE="generate"
PASS_ARGS=()

usage() {
  cat <<EOF
Usage: $(basename "$0") [--go-zenon-dir <path>] [--vet | --check-repro | --verify-faults] [-- <go-oracle args>]

Runs tools/go-oracle against a local read-only checkout/snapshot of
github.com/zenon-network/go-zenon (dev @ ${EXPECTED_COMMIT}) using a temporary
GOWORK workspace file, without mutating go.mod, go.sum, or the snapshot.

Options:
  --go-zenon-dir <path>  Path to go-zenon/dev checkout (or set GO_ZENON_DIR env var)
  --vet                  Run 'go vet ./...' instead of generating vectors
  --check-repro          Generate into two temp dirs and verify 0 diff between runs
                         and against ${DEFAULT_OUT} (vendored wycheproof_*.json files,
                         which go-oracle does not generate, are excluded)
  --verify-faults        Run Bend plasma/rewards scenarios and all 8 real go run -overlay
                         fault injections, printing exact observed node vs model lines
  -h, --help             Show this help message

Any remaining arguments are passed to 'go run .' (e.g. -out /path/to/dir).
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --go-zenon-dir)
      if [[ $# -lt 2 ]]; then
        echo "error: --go-zenon-dir requires a path argument" >&2
        exit 2
      fi
      GO_ZENON_DIR="$2"
      shift 2
      ;;
    --vet)
      MODE="vet"
      shift
      ;;
    --check-repro)
      MODE="check-repro"
      shift
      ;;
    --verify-faults)
      MODE="verify-faults"
      shift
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
    *)
      PASS_ARGS+=("$1")
      shift
      ;;
  esac
done

if [[ -z "${GO_ZENON_DIR}" ]]; then
  cat >&2 <<EOF
error: GO_ZENON_DIR is not set and --go-zenon-dir was not provided.
Set GO_ZENON_DIR to a local checkout or snapshot of github.com/zenon-network/go-zenon
at commit ${EXPECTED_COMMIT}, e.g.:
  GO_ZENON_DIR=/path/to/go-zenon-dev ./run.sh
EOF
  exit 2
fi

if [[ ! -d "${GO_ZENON_DIR}" || ! -f "${GO_ZENON_DIR}/go.mod" ]]; then
  echo "error: GO_ZENON_DIR (${GO_ZENON_DIR}) is not a valid go-zenon directory (missing go.mod)" >&2
  exit 2
fi

GO_ZENON_DIR="$(cd "${GO_ZENON_DIR}" && pwd)"

# Verify exact upstream commit from either .upstream-dev-commit or git HEAD.
ACTUAL_COMMIT=""
if [[ -f "${GO_ZENON_DIR}/.upstream-dev-commit" ]]; then
  ACTUAL_COMMIT="$(tr -d '[:space:]' < "${GO_ZENON_DIR}/.upstream-dev-commit")"
elif command -v git >/dev/null 2>&1 && git -C "${GO_ZENON_DIR}" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  ACTUAL_COMMIT="$(git -C "${GO_ZENON_DIR}" rev-parse HEAD)"
fi

if [[ -z "${ACTUAL_COMMIT}" ]]; then
  echo "error: cannot verify commit in ${GO_ZENON_DIR} (neither .upstream-dev-commit nor .git found)" >&2
  exit 2
fi

if [[ "${ACTUAL_COMMIT}" != "${EXPECTED_COMMIT}" ]]; then
  echo "error: go-zenon commit mismatch in ${GO_ZENON_DIR}: got ${ACTUAL_COMMIT}, expected ${EXPECTED_COMMIT}" >&2
  exit 2
fi

GO_BIN="${GO_BIN:-}"
if [[ -z "${GO_BIN}" ]]; then
  if command -v go >/dev/null 2>&1; then
    GO_BIN="$(command -v go)"
  elif [[ -x "/opt/homebrew/bin/go" ]]; then
    GO_BIN="/opt/homebrew/bin/go"
  else
    echo "error: go toolchain not found on PATH (or /opt/homebrew/bin/go)" >&2
    exit 2
  fi
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zenon-go-oracle.XXXXXX")"
trap 'rm -rf "${TMP_DIR}"' EXIT

WORK_FILE="${TMP_DIR}/go.work"
cat > "${WORK_FILE}" <<EOF
go 1.26.0

use (
	${SCRIPT_DIR}
)

replace github.com/zenon-network/go-zenon => ${GO_ZENON_DIR}
EOF

# Go 1.27's encoding/json writes other bytes than Go 1.26 for text that is not UTF-8. go-zenon-v1
# is released with Go 1.26.
export GOTOOLCHAIN="${GOTOOLCHAIN:-go1.26.11}"
export GOWORK="${WORK_FILE}"
export GO_ZENON_DIR="${GO_ZENON_DIR}"
export GO_BIN="${GO_BIN}"

cd "${SCRIPT_DIR}"

case "${MODE}" in
  vet)
    "${GO_BIN}" vet ./...
    echo "go-oracle: go vet ./... passed (go-zenon@${ACTUAL_COMMIT:0:12})"
    ;;
  generate)
    "${GO_BIN}" run . ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    ;;
  verify-faults)
    "${GO_BIN}" run . -verify-faults ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    ;;
  check-repro)
    RUN1="${TMP_DIR}/run1"
    RUN2="${TMP_DIR}/run2"
    "${GO_BIN}" run . -out "${RUN1}" ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    "${GO_BIN}" run . -out "${RUN2}" ${PASS_ARGS[@]+"${PASS_ARGS[@]}"}
    diff -ru "${RUN1}" "${RUN2}"
    echo "go-oracle: reproducibility check passed (run1 == run2, 0 diff)"
    if [[ -d "${DEFAULT_OUT}" ]]; then
      # `testdata/vectors/wycheproof_*.json` are vendored upstream Wycheproof suites
      # (e.g. the 325-case ChaCha20-Poly1305 set used by zenon-p2p's Noise tests), not
      # go-zenon outputs, so they are absent from every fresh generation by design.
      if compgen -G "${RUN1}/wycheproof_*.json" >/dev/null; then
        echo "error: go-oracle generated a wycheproof_*.json file; those names are reserved for vendored suites" >&2
        exit 1
      fi
      diff -ru -x 'wycheproof_*.json' "${DEFAULT_OUT}" "${RUN1}"
      echo "go-oracle: checked-in vectors match fresh generation (${DEFAULT_OUT} == run1, 0 diff; vendored wycheproof_*.json excluded)"
    fi
    ;;
esac
