#!/usr/bin/env bash
# One chain: ./run.sh <name> <driver flags>. Exit codes: 0 agree, 3 diverged, 2 harness error.
set -euo pipefail
[[ $# -ge 1 && "$1" != -* ]] || { echo "usage: $0 <run name> <driver flags>" >&2; exit 2; }
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${EXECDIFF_WORK:-${HERE}/../../../target/execdiff}"
NAME="$1"
shift
exec "${EXECDIFF_BIN:-${WORK}/bin/execdiff-hook}" -rsnode "${EXECDIFF_RSNODE:-${WORK}/bin/rsnode}" \
  -dir "${WORK}/runs/${NAME}" "$@"
