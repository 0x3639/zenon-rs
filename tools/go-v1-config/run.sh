#!/usr/bin/env bash
# Regenerates the fixtures go_v1_config_paths.json, go_v1_config_overlay.json,
# go_v1_default_data_paths.json, go_v1_startup_paths.json, go_v1_startup_settings.json,
# go_v1_network_keys.json and go_v1_hosts.json by running these programs inside an exported copy of go-zenon-v1 (its
# internal packages cannot be imported from another module).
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
cp "${HERE}/main.go" "${HERE}/overlay.go" "${HERE}/hosts.go" "${TMP}/cmd/gen-config-v1/"
cp "${HERE}/startup_paths_test.go" "${HERE}/startup_settings_test.go" "${TMP}/cmd/znnd/"
cp "${HERE}/default_data_path_test.go" "${TMP}/internal/node/"

cd "${TMP}"
# go-zenon-v1 releases are built with Go 1.26.
export GO_ZENON_V1_COMMIT="${COMMIT}" GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod
go build -o "${TMP}/gen-config-v1" ./cmd/gen-config-v1
mkdir "${TMP}/node" "${TMP}/app" "${TMP}/p2p" "${TMP}/common"
"${TMP}/gen-config-v1" > "${TMP}/node/go_v1_config_paths.json"
"${TMP}/gen-config-v1" overlay > "${TMP}/node/go_v1_config_overlay.json"
"${TMP}/gen-config-v1" keys > "${TMP}/p2p/go_v1_network_keys.json"
"${TMP}/gen-config-v1" hosts > "${TMP}/common/go_v1_hosts.json"
export DEFAULT_DATA_PATHS_OUT="${TMP}/node/go_v1_default_data_paths.json"
go test -count=1 -run '^TestWriteDefaultDataPaths$' ./internal/node > /dev/null
export STARTUP_PATHS_OUT="${TMP}/app/go_v1_startup_paths.json"
export STARTUP_SETTINGS_OUT="${TMP}/app/go_v1_startup_settings.json"
go test -count=1 -run '^TestWriteStartup(Paths|Settings)$' ./cmd/znnd > /dev/null
for crate in node app p2p common; do
  mkdir -p "${CRATES}/zenon-${crate}/tests/fixtures"
  cp "${TMP}/${crate}"/*.json "${CRATES}/zenon-${crate}/tests/fixtures/"
done
