#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CRATE_NAME="hwp2x"
CRATES_INDEX_URL="${SEMVER_CRATES_INDEX_URL:-https://index.crates.io/hw/p2/hwp2x}"
BASELINE_REV="${SEMVER_BASELINE_REV:-}"
BASELINE_VERSION="${SEMVER_BASELINE_VERSION:-}"
EXTRA_ARGS=()

usage() {
  cat <<'EOF'
Usage: scripts/check_semver.sh [--baseline-rev <rev> | --baseline-version <ver>] [-- <extra cargo-semver-checks args>]

Runs `cargo semver-checks check-release --only-explicit-features` with
deterministic baseline resolution that works both before and after the first
crates.io release:
  1. Published crates.io release (when available and SEMVER_OFFLINE != 1)
  2. Latest `v*` git tag (`--baseline-rev <tag>`)
  3. Pull request base branch (`--baseline-rev origin/<GITHUB_BASE_REF>`)
  4. Pre-publish `HEAD` self-check (`--baseline-rev HEAD`) so the full lint
     engine genuinely compiles rustdoc JSON and runs without silent skips.

Options:
  --baseline-rev <rev>      Compare against a specific git revision.
  --baseline-version <ver>  Compare against a specific crates.io version.
  -h, --help                Show this help message.

Environment:
  SEMVER_BASELINE_REV       Override git revision baseline.
  SEMVER_BASELINE_VERSION   Override crates.io version baseline.
  SEMVER_OFFLINE=1          Skip crates.io sparse index lookup.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --baseline-rev)
      [[ $# -ge 2 ]] || { echo "ERROR: --baseline-rev requires a value" >&2; exit 2; }
      BASELINE_REV="$2"
      shift 2
      ;;
    --baseline-version)
      [[ $# -ge 2 ]] || { echo "ERROR: --baseline-version requires a value" >&2; exit 2; }
      BASELINE_VERSION="$2"
      shift 2
      ;;
    --)
      shift
      EXTRA_ARGS+=("$@")
      break
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -n "$BASELINE_REV" && -n "$BASELINE_VERSION" ]]; then
  echo "ERROR: Specify at most one of --baseline-rev or --baseline-version." >&2
  exit 2
fi

if ! cargo semver-checks --version >/dev/null 2>&1; then
  echo "ERROR: cargo-semver-checks is not installed." >&2
  echo "Install it with: cargo install --locked cargo-semver-checks --version 0.52.0" >&2
  exit 1
fi

run_check() {
  local desc="$1"
  shift
  echo "Running cargo-semver-checks (${desc})..."
  cargo semver-checks check-release \
    --manifest-path "$ROOT/Cargo.toml" \
    --only-explicit-features \
    "$@" \
    ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}
}

# Explicit overrides first
if [[ -n "$BASELINE_VERSION" ]]; then
  run_check "explicit crates.io version ${BASELINE_VERSION}" --baseline-version "$BASELINE_VERSION"
  exit 0
fi

if [[ -n "$BASELINE_REV" ]]; then
  run_check "explicit git rev ${BASELINE_REV}" --baseline-rev "$BASELINE_REV"
  exit 0
fi

# Tier 1: Published crates.io release (non-yanked) — Fail-Closed on network/HTTP errors
if [[ "${SEMVER_OFFLINE:-0}" != "1" ]]; then
  if ! command -v curl >/dev/null 2>&1; then
    echo "ERROR: curl is required to query crates.io sparse index (${CRATES_INDEX_URL})." >&2
    echo "Install curl or set SEMVER_OFFLINE=1 to skip crates.io lookup explicitly." >&2
    exit 1
  fi
  TMP_INDEX="$(mktemp)"
  trap 'rm -f "$TMP_INDEX"' EXIT
  CURL_EXIT=0
  HTTP_CODE="$(curl -sSL --max-time 5 -o "$TMP_INDEX" -w '%{http_code}' "$CRATES_INDEX_URL" 2>/dev/null)" || CURL_EXIT=$?
  if [[ "$CURL_EXIT" -ne 0 ]]; then
    echo "ERROR: Failed to query crates.io index (${CRATES_INDEX_URL}, curl exit ${CURL_EXIT})." >&2
    echo "Refusing to silently fall back to a local baseline; retry or set SEMVER_OFFLINE=1." >&2
    exit 1
  fi
  case "$HTTP_CODE" in
    200)
      if grep -q '"yanked":false' "$TMP_INDEX"; then
        run_check "crates.io latest published release for ${CRATE_NAME}"
        exit 0
      fi
      ;;
    404)
      # Crate is not yet published on crates.io; fall through to git baseline tiers.
      ;;
    *)
      echo "ERROR: Unexpected HTTP ${HTTP_CODE} from crates.io index (${CRATES_INDEX_URL})." >&2
      echo "Refusing to silently fall back to a local baseline; retry or set SEMVER_OFFLINE=1." >&2
      exit 1
      ;;
  esac
fi

# Tier 2: Latest v* git tag
LATEST_TAG="$(git tag -l 'v*' --sort=-v:refname | head -n 1 || true)"
if [[ -n "$LATEST_TAG" ]]; then
  run_check "latest git tag ${LATEST_TAG}" --baseline-rev "$LATEST_TAG"
  exit 0
fi

# Tier 3: Pull request base branch in CI
if [[ "${GITHUB_EVENT_NAME:-}" == "pull_request" && -n "${GITHUB_BASE_REF:-}" ]]; then
  PR_BASE="origin/${GITHUB_BASE_REF}"
  if git rev-parse --verify --quiet "${PR_BASE}^{commit}" >/dev/null; then
    run_check "PR base ${PR_BASE}" --baseline-rev "$PR_BASE"
    exit 0
  fi
fi

# Tier 4: Pre-publish HEAD self-check (ensures genuine rustdoc + lint execution)
HEAD_SHA="$(git rev-parse --short HEAD)"
run_check "pre-publish self-check against HEAD (${HEAD_SHA})" --baseline-rev HEAD
