#!/usr/bin/env bash
# Regenerates go_v1_config_paths.json, go_v1_startup_paths.json and go_v1_network_keys.json by running
# these programs inside an exported copy of go-zenon-v1 (its internal packages cannot be imported from
# another module).
#
# Usage: GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-v1-config/run.sh
set -euo pipefail

COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CRATES="${HERE}/../../crates"
: "${GO_ZENON_V1_DIR:?set GO_ZENON_V1_DIR to a go-zenon-v1 checkout that contains ${COMMIT}}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/go-v1-config.XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive "${COMMIT}" | tar -x -C "${TMP}"
mkdir "${TMP}/cmd/gen-config-v1"
cp "${HERE}/main.go" "${TMP}/cmd/gen-config-v1/"
cp "${HERE}/startup_paths_test.go" "${TMP}/cmd/znnd/"

cd "${TMP}"
# go-zenon-v1 releases are built with Go 1.26.
export GO_ZENON_V1_COMMIT="${COMMIT}" GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod
go build -o "${TMP}/gen-config-v1" ./cmd/gen-config-v1
"${TMP}/gen-config-v1" > "${TMP}/config_paths.json"
"${TMP}/gen-config-v1" keys > "${TMP}/network_keys.json"
STARTUP_PATHS_OUT="${TMP}/startup_paths.json" go test -count=1 -run '^TestWriteStartupPaths$' ./cmd/znnd > /dev/null
cp "${TMP}/config_paths.json" "${CRATES}/zenon-node/tests/fixtures/go_v1_config_paths.json"
mkdir -p "${CRATES}/zenon-app/tests/fixtures" "${CRATES}/zenon-p2p/tests/fixtures"
cp "${TMP}/network_keys.json" "${CRATES}/zenon-p2p/tests/fixtures/go_v1_network_keys.json"
cp "${TMP}/startup_paths.json" "${CRATES}/zenon-app/tests/fixtures/go_v1_startup_paths.json"
