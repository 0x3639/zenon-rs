#!/usr/bin/env bash
# Regenerates crates/zenon-app/tests/fixtures/go_v1_devnet_keygen.json: what the program
# devnet-keygen of go-zenon-v1 prints and writes for the command lines in main.go.
#
# Usage: GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-v1-devnet-keygen/run.sh
set -euo pipefail

COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="${HERE}/../../crates/zenon-app/tests/fixtures/go_v1_devnet_keygen.json"
: "${GO_ZENON_V1_DIR:?set GO_ZENON_V1_DIR to a go-zenon-v1 checkout that contains ${COMMIT}}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/go-v1-devnet-keygen.XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive "${COMMIT}" | tar -x -C "${TMP}"
mkdir "${TMP}/cmd/gen-devnet-keygen-v1"
cp "${HERE}/main.go" "${TMP}/cmd/gen-devnet-keygen-v1/"

# The rights of new files are recorded.
umask 022
cd "${TMP}"
# go-zenon-v1 releases are built with Go 1.26.
export GO_ZENON_V1_COMMIT="${COMMIT}" GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod
go build -o keygen ./cmd/devnet-keygen
go run ./cmd/gen-devnet-keygen-v1 "${TMP}/keygen" > "${TMP}/recorded.json"
cp "${TMP}/recorded.json" "${OUT}"
