#!/usr/bin/env bash
# Regenerates crates/zenon-common/tests/fixtures/go_v1_log.json by running this test inside an
# exported copy of go-zenon-v1 (its internal packages cannot be imported from another module).
#
# Usage: GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-v1-log/run.sh
set -euo pipefail

COMMIT="5bc3368fc87ada94394dfddb98320757bac3db65"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="${HERE}/../../crates/zenon-common/tests/fixtures/go_v1_log.json"
: "${GO_ZENON_V1_DIR:?set GO_ZENON_V1_DIR to a go-zenon-v1 checkout that contains ${COMMIT}}"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/go-v1-log.XXXXXX")"
trap 'rm -rf "${TMP}"' EXIT
git -C "${GO_ZENON_V1_DIR}" archive "${COMMIT}" | tar -x -C "${TMP}"
# The level names of the configuration are read by a function of this package.
cp "${HERE}/log_lines_test.go" "${TMP}/internal/node/"

cd "${TMP}"
# go-zenon-v1 releases are built with Go 1.26.
export GO_ZENON_V1_COMMIT="${COMMIT}" GOTOOLCHAIN=go1.26.11 GOFLAGS=-mod=mod
export LOG_LINES_OUT="${TMP}/go_v1_log.json"
go test -count=1 -run '^TestWriteLogLines$' ./internal/node > /dev/null
mkdir -p "$(dirname "${OUT}")"
cp "${LOG_LINES_OUT}" "${OUT}"
