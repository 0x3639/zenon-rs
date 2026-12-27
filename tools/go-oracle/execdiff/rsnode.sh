#!/usr/bin/env bash
# Runs cargo on rsnode, which is not in the workspace: ./rsnode.sh <cargo command> [arguments]
# Everything is written to $EXECDIFF_WORK (default: target/execdiff).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "${HERE}/../../.." && pwd)"
WORK="${EXECDIFF_WORK:-${REPO}/target/execdiff}"
[[ $# -gt 0 ]] || { echo "usage: $0 <cargo command> [arguments]" >&2; exit 2; }

# It is built from a copy, because cargo writes a Cargo.lock next to it. The copy lies as deep below
# STAGE as the original below the repository, so its relative paths lead to the links. The lock file is
# the one of the product: cargo only drops the packages that rsnode does not use.
mkdir -p "${WORK}"
WORK="$(cd "${WORK}" && pwd)"
STAGE="${WORK}/stage"
RSNODE="${STAGE}/tools/go-oracle/execdiff/rsnode"
mkdir -p "${RSNODE}/src"
ln -sfn "${REPO}/crates" "${STAGE}/crates"
ln -sfn "${REPO}/Cargo.toml" "${STAGE}/Cargo.toml"
cp "${HERE}/rsnode/Cargo.toml" "${REPO}/Cargo.lock" "${RSNODE}/"
cp "${HERE}/rsnode/src/main.rs" "${RSNODE}/src/"
COMMAND="$1"
shift
CARGO_TARGET_DIR="${WORK}/cargo" cargo "${COMMAND}" --manifest-path "${RSNODE}/Cargo.toml" "$@"
