#!/usr/bin/env bash
# Builds the execution differential: ./build.sh <path to a go-zenon-v1 checkout>
# The checkout is only read. Everything is written to $EXECDIFF_WORK (default: target/execdiff).
set -euo pipefail

REFERENCE="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "${HERE}/../../.." && pwd)"
WORK="${EXECDIFF_WORK:-${REPO}/target/execdiff}"
JOBS="${JOBS:-4}"

fail() {
  echo "error: $*" >&2
  exit 2
}

V1="${1:-${GO_ZENON_V1_DIR:-}}"
[[ -n "${V1}" ]] || fail "usage: $0 <path to a go-zenon-v1 checkout> (or set GO_ZENON_V1_DIR)"
git -C "${V1}" cat-file -e "${REFERENCE}^{commit}" 2>/dev/null ||
  fail "${V1} is not a git checkout that contains commit ${REFERENCE}"

mkdir -p "${WORK}/bin" "${WORK}/hook"
WORK="$(cd "${WORK}" && pwd)"
TREE="${WORK}/go-zenon-v1"
STAMP="${TREE}/.exported-commit"
if [[ "$(cat "${STAMP}" 2>/dev/null)" != "${REFERENCE}" ]]; then
  [[ ! -e "${TREE}" ]] || fail "${TREE} is not a finished export of ${REFERENCE}: remove it first"
  mkdir "${TREE}"
  git -C "${V1}" archive --format=tar "${REFERENCE}" | tar -xf - -C "${TREE}"
  [[ ! -e "${TREE}/cmd/execdiff" ]] || fail "go-zenon-v1 already has a cmd/execdiff"
  echo "${REFERENCE}" >"${STAMP}"
fi

# The driver uses go-zenon-v1's internal packages, so it is compiled inside the exported module.
mkdir -p "${TREE}/cmd/execdiff"
rm -f "${TREE}/cmd/execdiff/"*.go
cp "${HERE}/driver/"*.go "${TREE}/cmd/execdiff/"

export GOTOOLCHAIN="${GOTOOLCHAIN:-go1.26.11}" GOWORK=off GOFLAGS=-mod=mod
GO=(go build -p "${JOBS}" -ldflags "-X main.reference=${REFERENCE}")
cd "${TREE}"
# execdiff runs the unchanged reference code.
"${GO[@]}" -o "${WORK}/bin/execdiff" ./cmd/execdiff
# execdiff-hook also reports why a contract receive reverted: a build overlay adds one call to a
# function that only stores the reason.
python3 "${HERE}/hook.py" "${TREE}" "${WORK}/hook"
"${GO[@]}" -overlay "${WORK}/hook/overlay.json" -tags hook -o "${WORK}/bin/execdiff-hook" ./cmd/execdiff

# rsnode is built from a copy, because cargo writes a Cargo.lock next to it. The copy lies as deep below
# STAGE as the original below the repository, so its relative paths lead to the links. The lock file is
# the one of the product: cargo only drops the packages that rsnode does not use.
STAGE="${WORK}/stage"
RSNODE="${STAGE}/tools/go-oracle/execdiff/rsnode"
mkdir -p "${RSNODE}/src"
ln -sfn "${REPO}/crates" "${STAGE}/crates"
ln -sfn "${REPO}/Cargo.toml" "${STAGE}/Cargo.toml"
cp "${HERE}/rsnode/Cargo.toml" "${REPO}/Cargo.lock" "${RSNODE}/"
cp "${HERE}/rsnode/src/main.rs" "${RSNODE}/src/"
CARGO_TARGET_DIR="${WORK}/cargo" cargo build --release --jobs "${JOBS}" \
  --manifest-path "${RSNODE}/Cargo.toml"
cp "${WORK}/cargo/release/execdiff-rsnode" "${WORK}/bin/rsnode"
echo "built ${WORK}/bin/{execdiff,execdiff-hook,rsnode} (go-zenon-v1@${REFERENCE:0:12})"
