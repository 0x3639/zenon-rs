#!/usr/bin/env bash
# Builds the Go side of the mixed testnet: ./build.sh <path to a go-zenon-v1 checkout> <directory>
# The checkout is only read. The directory gets the export of the reference commit and
#   bin/znnd            the node
#   bin/statedump       writes the state of a node that does not run (statedump/main.go)
#   bin/v1-fuzzer       go-zenon-v1's own mixed testnet suite
set -euo pipefail

# dev of go-zenon-v1 with its pull request #239: git fetch origin pull/239/head
REFERENCE="0839de2870e157d746a6509043364d756d202451"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
JOBS="${JOBS:-4}"

fail() {
  echo "error: $*" >&2
  exit 2
}

[[ $# -eq 2 ]] || fail "usage: $0 <path to a go-zenon-v1 checkout> <directory>"
V1="$1"
git -C "${V1}" cat-file -e "${REFERENCE}^{commit}" 2>/dev/null ||
  fail "${V1} is not a git checkout that contains commit ${REFERENCE}"
mkdir -p "$2/bin"
WORK="$(cd "$2" && pwd)"
TREE="${WORK}/go-zenon-v1"
STAMP="${TREE}/.exported-commit"
if [[ "$(cat "${STAMP}" 2>/dev/null)" != "${REFERENCE}" ]]; then
  [[ ! -e "${TREE}" ]] || fail "${TREE} is not a finished export of ${REFERENCE}: remove it first"
  mkdir "${TREE}"
  git -C "${V1}" archive --format=tar "${REFERENCE}" | tar -xf - -C "${TREE}"
  [[ ! -e "${TREE}/cmd/statedump" ]] || fail "go-zenon-v1 already has a cmd/statedump"
  echo "${REFERENCE}" >"${STAMP}"
fi
mkdir -p "${TREE}/cmd/statedump"
cp "${HERE}/statedump/main.go" "${TREE}/cmd/statedump/main.go"

export GOTOOLCHAIN="${GOTOOLCHAIN:-go1.26.11}" GOWORK=off GOFLAGS=-mod=mod
cd "${TREE}"
go build -p "${JOBS}" -trimpath -o "${WORK}/bin/znnd" ./cmd/znnd
go build -p "${JOBS}" -trimpath -o "${WORK}/bin/statedump" ./cmd/statedump
go build -p "${JOBS}" -trimpath -o "${WORK}/bin/v1-fuzzer" ./cmd/mixed-testnet-fuzzer
echo "built ${WORK}/bin/{znnd,statedump,v1-fuzzer} (go-zenon-v1@${REFERENCE:0:12})"
