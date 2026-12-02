#!/usr/bin/env bash
set -euo pipefail

# Computes the zenon-rs znnd/libznn release version from the current git checkout.
# Mirrors go-zenon's .github/scripts/determine-version.sh while supporting
# early-beta repositories prior to their first v* git tag (falling back to the
# workspace version in Cargo.toml) and classifying v0.* / beta / rc / dev /
# testnet builds as pre-releases.
#
# Inputs (env):
#   REF_TYPE        - "tag" or "branch" (mirrors github.ref_type)
#   REF_NAME        - tag name or branch name (mirrors github.ref_name)
#   PUBLISH_OVERRIDE - optional "true" / "false" (e.g. from workflow_dispatch)
#
# Outputs: printed to stdout as key=value lines, and appended to $GITHUB_OUTPUT
# when that variable is set.

read_cargo_base_version() {
  if [ -f "Cargo.toml" ]; then
    local v
    v="$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' Cargo.toml)"
    if [ -n "$v" ]; then
      printf 'v%s' "$v"
      return 0
    fi
  fi
  printf 'v0.1.0'
}

if [ "${REF_TYPE}" = "tag" ]; then
  VERSION="${REF_NAME}"
  PUBLISH="true"
  case "${REF_NAME}" in
    v0.* | *-alpha* | *-beta* | *-rc* | *-dev | *-dev-* | *-dev.* | *-testnet | *-testnet-* | *-testnet.*)
      PRERELEASE="true"
      ;;
    *)
      PRERELEASE="false"
      ;;
  esac
else
  BASE_TAG="$(git describe --tags --abbrev=0 --match 'v[0-9]*' \
    --exclude '*-dev' --exclude '*-dev-*' --exclude '*-dev.*' \
    --exclude '*-testnet' --exclude '*-testnet-*' --exclude '*-testnet.*' \
    --exclude '*-beta-*' 2>/dev/null || true)"
  if [ -n "$BASE_TAG" ]; then
    BASE_VERSION="${BASE_TAG%-alphanet}"
    COUNT="$(git rev-list "${BASE_TAG}..HEAD" --count)"
  else
    BASE_VERSION="$(read_cargo_base_version)"
    COUNT="$(git rev-list HEAD --count)"
  fi
  HASH="$(git rev-parse --short HEAD)"

  case "${REF_NAME}" in
    main)
      VERSION="${BASE_VERSION}-beta-${COUNT}-g${HASH}"
      PRERELEASE="true"
      PUBLISH="true"
      ;;
    dev | develop)
      VERSION="${BASE_VERSION}-dev-${COUNT}-g${HASH}"
      PRERELEASE="true"
      PUBLISH="true"
      ;;
    testnet)
      VERSION="${BASE_VERSION}-testnet-${COUNT}-g${HASH}"
      PRERELEASE="true"
      PUBLISH="true"
      ;;
    *)
      VERSION="${BASE_VERSION}-beta-${COUNT}-g${HASH}"
      PRERELEASE="true"
      # Non-channel branches build downloadable test artifacts without minting
      # a release tag unless explicitly overridden.
      PUBLISH="false"
      ;;
  esac
fi

if [ -n "${PUBLISH_OVERRIDE:-}" ]; then
  case "${PUBLISH_OVERRIDE}" in
    true | false) PUBLISH="${PUBLISH_OVERRIDE}" ;;
    *)
      echo "PUBLISH_OVERRIDE must be 'true' or 'false' (got '${PUBLISH_OVERRIDE}')" >&2
      exit 1
      ;;
  esac
fi

RELEASE_NAME="${VERSION}"
if [ "${PRERELEASE}" = "true" ]; then
  RELEASE_NAME="${VERSION} (Early Beta)"
fi

OUTPUT="version=$VERSION
release_name=$RELEASE_NAME
release_tag=$VERSION
prerelease=$PRERELEASE
publish=$PUBLISH"

echo "$OUTPUT"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "$OUTPUT" >> "$GITHUB_OUTPUT"
fi
