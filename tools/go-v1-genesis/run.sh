#!/usr/bin/env bash
# Regenerates crates/zenon-genesis/tests/fixtures/go_v1_genesis.json by running this program inside an
# exported copy of go-zenon-v1 (its internal packages cannot be imported from another module).
#
# Usage: GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-v1-genesis/run.sh [output-file]
set -euo pipefail

COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="${1:-${HERE}/../../crates/zenon-genesis/tests/fixtures/go_v1_genesis.json}"
: "${GO_ZENON_V1_DIR:?set GO_ZENON_V1_DIR to a go-zenon-v1 checkout that contains ${COMMIT}}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/go-v1-genesis.XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive "${COMMIT}" | tar -x -C "${TMP}"
mkdir "${TMP}/cmd/gen-genesis-v1"
cp "${HERE}"/*.go "${HERE}/documents.txt" "${TMP}/cmd/gen-genesis-v1/"

# Only Go runs there: a relative output file is one of the caller's directory.
# go-zenon-v1 releases are built with Go 1.26; encoding/json words its errors differently in 1.27.
(
  cd "${TMP}"
  GO_ZENON_V1_COMMIT="${COMMIT}" GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod go run ./cmd/gen-genesis-v1
) > "${TMP}/vectors.json"
mv "${TMP}/vectors.json" "${OUT}"
