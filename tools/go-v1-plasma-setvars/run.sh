#!/usr/bin/env bash
# Regenerates crates/zenon-app/tests/fixtures/go_v1_plasma_setvars.json: what the program
# plasma-setvars of go-zenon-v1 does with the command lines, URLs, prices and answers of nodes in
# record_test.go. Everything stays on this machine: the nodes are scripts on 127.0.0.1.
#
# Usage: GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-v1-plasma-setvars/run.sh
set -euo pipefail

COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="${HERE}/../../crates/zenon-app/tests/fixtures/go_v1_plasma_setvars.json"
: "${GO_ZENON_V1_DIR:?set GO_ZENON_V1_DIR to a go-zenon-v1 checkout that contains ${COMMIT}}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/go-v1-plasma-setvars.XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive "${COMMIT}" | tar -x -C "${TMP}"
# In the package of the program, for the functions that it does not export.
cp "${HERE}/record_test.go" "${TMP}/cmd/plasma-setvars/"

cd "${TMP}"
# go-zenon-v1 releases are built with Go 1.26.
export GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod
go build -o setvars ./cmd/plasma-setvars
RECORD_PROGRAM="${TMP}/setvars" RECORD_OUT="${TMP}/recorded.json" \
  go test -count=1 -run '^TestRecord$' ./cmd/plasma-setvars
cp "${TMP}/recorded.json" "${OUT}"
