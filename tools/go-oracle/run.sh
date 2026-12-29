#!/usr/bin/env bash
set -euo pipefail

EXPECTED_COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VECTORS="${REPO_ROOT}/testdata/vectors"
SUMS="${VECTORS}/go-oracle.sha256"

GO_ZENON_V1_DIR="${GO_ZENON_V1_DIR:-}"
MODE="generate"
OUT="${VECTORS}"
ONLY=""

usage() {
  cat <<USAGE
Usage: $(basename "$0") [--go-zenon-v1-dir <path>] [--vet | --check-repro | --check-sums] [--out <dir>] [--only <a.json,b.json>]

Generates the golden vectors with the code of go-zenon-v1 (dev @ ${EXPECTED_COMMIT}).
The commit is exported with 'git archive' into a temporary directory and the generator is
compiled inside that copy, because go-zenon-v1 keeps its packages under internal/. The
checkout is only read.

Options:
  --go-zenon-v1-dir <path>  A git checkout of go-zenon-v1 that contains the commit above
                            (or set GO_ZENON_V1_DIR)
  --out <dir>               Output directory (default: testdata/vectors)
  --only <files>            Comma-separated vector files to generate (default: all)
  --vet                     Run gofmt and 'go vet' on the generator instead of generating
  --check-repro             Generate twice into temporary directories and require that both
                            runs and testdata/vectors are identical (wycheproof_*.json and
                            rpc_v1_*.json, which go-oracle does not generate, are skipped)
  --check-sums              Require that neither the generator nor a vector has changed since the
                            vectors were last generated. Needs neither Go nor go-zenon-v1
  -h, --help                Show this help message
USAGE
}

fail() {
  echo "error: $*" >&2
  exit 2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --go-zenon-v1-dir | --out | --only)
      [[ $# -ge 2 ]] || fail "$1 requires an argument"
      case "$1" in
        --go-zenon-v1-dir) GO_ZENON_V1_DIR="$2" ;;
        --out) OUT="$2" ;;
        --only) ONLY="$2" ;;
      esac
      shift 2
      ;;
    --vet | --check-repro | --check-sums)
      MODE="${1#--}"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      fail "unknown argument $1"
      ;;
  esac
done

if command -v shasum >/dev/null; then
  SHA256=(shasum -a 256)
else
  SHA256=(sha256sum)
fi

# The hashes of the generator and of the vectors it writes.
sums() {
  (
    cd "${REPO_ROOT}"
    export LC_ALL=C
    for file in tools/go-oracle/{run.sh,*.go,exports/*/*.go} testdata/vectors/*.json; do
      case "${file##*/}" in
        wycheproof_*.json | rpc_v1_*.json) ;;
        *) "${SHA256[@]}" "${file}" ;;
      esac
    done
  )
}

check_sums() {
  sums | diff "${SUMS}" - ||
    fail "the generator or a vector has changed since the vectors were made: run tools/go-oracle/run.sh"
}

if [[ "${MODE}" == "check-sums" ]]; then
  check_sums
  echo "go-oracle: the vectors are those of the generator"
  exit 0
fi

[[ -n "${GO_ZENON_V1_DIR}" ]] || fail "set GO_ZENON_V1_DIR or pass --go-zenon-v1-dir (a go-zenon-v1 checkout with commit ${EXPECTED_COMMIT})"
# The commit id names the exact tree, so neither the checked-out branch nor local edits matter.
git -C "${GO_ZENON_V1_DIR}" cat-file -e "${EXPECTED_COMMIT}^{commit}" 2>/dev/null ||
  fail "${GO_ZENON_V1_DIR} is not a git checkout that contains commit ${EXPECTED_COMMIT}"

if [[ "${MODE}" == "generate" ]]; then
  mkdir -p "${OUT}"
  OUT="$(cd "${OUT}" && pwd)"
fi

export GO_BIN="${GO_BIN:-$(command -v go || true)}"
[[ -n "${GO_BIN}" ]] || GO_BIN="/opt/homebrew/bin/go"
[[ -x "${GO_BIN}" ]] || fail "go toolchain not found on PATH (or /opt/homebrew/bin/go)"
# go-zenon-v1's CI and releases use Go 1.26. Go 1.27's encoding/json writes other bytes for text
# that is not UTF-8.
export GOTOOLCHAIN="${GOTOOLCHAIN:-go1.26.11}" GOWORK=off
case "$(cd / && "${GO_BIN}" env GOVERSION)" in
  go1.26 | go1.26.*) ;;
  *) fail "the vectors need Go 1.26, not $(cd / && "${GO_BIN}" env GOVERSION)" ;;
esac

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zenon-go-oracle.XXXXXX")"
trap 'rm -rf "${TMP_DIR}"' EXIT

TREE="${TMP_DIR}/go-zenon-v1"
mkdir "${TREE}"
git -C "${GO_ZENON_V1_DIR}" archive --format=tar "${EXPECTED_COMMIT}" | tar -xf - -C "${TREE}"
EXPORT_SHIM="${TREE}/internal/p2p/legacy/oracle_export.go"
[[ ! -e "${TREE}/tools/go-oracle" && ! -e "${EXPORT_SHIM}" ]] || fail "go-zenon-v1 already has files where the generator goes"
mkdir -p "${TREE}/tools/go-oracle"
cp "${SCRIPT_DIR}"/*.go "${TREE}/tools/go-oracle/"
cp "${SCRIPT_DIR}/exports/p2p_legacy/oracle_export.go" "${EXPORT_SHIM}"

cd "${TREE}"

if [[ "${MODE}" == "vet" ]]; then
  UNFORMATTED="$("$("${GO_BIN}" env GOROOT)/bin/gofmt" -l "${SCRIPT_DIR}")"
  [[ -z "${UNFORMATTED}" ]] || fail "not gofmt-formatted: ${UNFORMATTED}"
  "${GO_BIN}" vet ./tools/go-oracle ./internal/p2p/legacy
  echo "go-oracle: gofmt and go vet passed (go-zenon-v1@${EXPECTED_COMMIT:0:12})"
  exit 0
fi

ORACLE="${TMP_DIR}/go-oracle"
"${GO_BIN}" build -o "${ORACLE}" ./tools/go-oracle
# The generator must run in the exported tree: the Bend faults are built from it with an overlay.
generate() {
  "${ORACLE}" -bend-dir "${REPO_ROOT}/test/bend" -only "${ONLY}" -out "$1"
}

if [[ "${MODE}" == "generate" ]]; then
  generate "${OUT}"
  if [[ "${OUT}" == "${VECTORS}" && -z "${ONLY}" ]]; then
    sums >"${SUMS}"
  fi
  exit 0
fi

RUN1="${TMP_DIR}/run1"
RUN2="${TMP_DIR}/run2"
generate "${RUN1}" &
FIRST=$!
generate "${RUN2}" >/dev/null
wait "${FIRST}"
diff -ru "${RUN1}" "${RUN2}"
echo "go-oracle: reproducibility check passed (run1 == run2, 0 diff)"
if compgen -G "${RUN1}/wycheproof_*.json" >/dev/null || compgen -G "${RUN1}/rpc_v1_*.json" >/dev/null; then
  fail "go-oracle generated a wycheproof_*.json or rpc_v1_*.json file; those names belong to others"
fi
if [[ -n "${ONLY}" ]]; then
  for f in ${ONLY//,/ }; do
    diff -u "${VECTORS}/${f}" "${RUN1}/${f}"
  done
else
  diff -ru -x 'wycheproof_*.json' -x 'rpc_v1_*.json' -x "${SUMS##*/}" "${VECTORS}" "${RUN1}"
  check_sums
fi
echo "go-oracle: checked-in vectors match fresh generation (${VECTORS} == run1, 0 diff; wycheproof_*.json and rpc_v1_*.json excluded)"
