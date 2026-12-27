#!/usr/bin/env bash
# Regenerates these files in crates/zenon-app/tests/fixtures:
# - go_v1_cli.json: what the programs znnd and genesishash of go-zenon-v1 print, and their exit
#   codes, for the command lines in main.go, and how a running node ends after signals.
# - go_v1_libznn.json: the same for the configurations that controller_test.go gives to its libznn.
#
# Usage: GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-v1-cli/run.sh
set -euo pipefail

COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="${HERE}/../../crates/zenon-app/tests/fixtures"
GENESIS="${HERE}/../../crates/zenon-genesis/tests/fixtures/devnet_genesis.json"
: "${GO_ZENON_V1_DIR:?set GO_ZENON_V1_DIR to a go-zenon-v1 checkout that contains ${COMMIT}}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/go-v1-cli.XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive "${COMMIT}" | tar -x -C "${TMP}"
mkdir "${TMP}/cmd/gen-cli-v1" "${TMP}/bin"
cp "${HERE}/main.go" "${TMP}/cmd/gen-cli-v1/"
cp "${HERE}/controller_test.go" "${TMP}/cmd/libznn/"

cd "${TMP}"
# go-zenon-v1 releases are built with Go 1.26.
export GO_ZENON_V1_COMMIT="${COMMIT}" GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod
go build -ldflags "-X main.Version=<version> -X main.Commit=<commit>" -o bin ./cmd/znnd ./cmd/genesishash
go run ./cmd/gen-cli-v1 "${TMP}/bin" "${GENESIS}" > "${TMP}/go_v1_cli.json"
export CONTROLLER_OUT="${TMP}/go_v1_libznn.json"
go test -count=1 -run '^TestWriteController$' ./cmd/libznn > /dev/null
cp "${TMP}/go_v1_cli.json" "${TMP}/go_v1_libznn.json" "${OUT}/"
