#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT}"

PRINT_PLAN=0
RELEASE_TYPE="${SEMVER_RELEASE_TYPE:-minor}"
OVERRIDE_BASELINE_REV="${SEMVER_BASELINE_REV:-}"
BASELINE_FILE="docs/api/semver-baseline.txt"
CRATE_NAME="hwp2x"

usage() {
  cat <<'EOF'
Usage: scripts/run_semver_checks.sh [--print-plan] [--release-type <major|minor|patch>] [--baseline-rev <rev>]

Runs cargo-semver-checks against the single-crate hwp2x Rust library API
(--package hwp2x --only-explicit-features --release-type minor).

3-tier baseline auto-resolution:
  1. Published on crates.io sparse index (https://index.crates.io/hw/p2/hwp2x)
  2. Pull request base ref (origin/${GITHUB_BASE_REF})
  3. Latest v* git tag, else pinned 40-char SHA in docs/api/semver-baseline.txt
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --print-plan)
      PRINT_PLAN=1
      shift
      ;;
    --release-type)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --release-type requires a value" >&2
        exit 2
      fi
      RELEASE_TYPE="$2"
      shift 2
      ;;
    --baseline-rev)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --baseline-rev requires a value" >&2
        exit 2
      fi
      OVERRIDE_BASELINE_REV="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "${RELEASE_TYPE}" in
  major|minor|patch) ;;
  *)
    echo "ERROR: unsupported --release-type '${RELEASE_TYPE}' (expected major|minor|patch)" >&2
    exit 2
    ;;
esac

sparse_index_url() {
  local lower
  lower="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  local len="${#lower}"
  if (( len == 1 )); then
    printf 'https://index.crates.io/1/%s' "${lower}"
  elif (( len == 2 )); then
    printf 'https://index.crates.io/2/%s' "${lower}"
  elif (( len == 3 )); then
    printf 'https://index.crates.io/3/%s/%s' "${lower:0:1}" "${lower}"
  else
    printf 'https://index.crates.io/%s/%s/%s' "${lower:0:2}" "${lower:2:2}" "${lower}"
  fi
}

is_published_on_crates_io() {
  local crate_name="$1"
  if [[ -n "${OVERRIDE_BASELINE_REV}" || "${SEMVER_OFFLINE:-0}" == "1" || "${SEMVER_FORCE_BASELINE:-}" == "git" || "${SEMVER_FORCE_GIT_BASELINE:-0}" == "1" ]]; then
    return 1
  fi
  if [[ "${SEMVER_FORCE_BASELINE:-}" == "crates-io" ]]; then
    return 0
  fi
  if ! command -v curl >/dev/null 2>&1; then
    echo "ERROR: curl is required to query crates.io sparse index (set SEMVER_OFFLINE=1 to skip explicitly)." >&2
    exit 1
  fi

  local url
  url="${SEMVER_CRATES_INDEX_URL:-$(sparse_index_url "${crate_name}")}"
  local tmp_index
  tmp_index="$(mktemp)"
  local curl_exit=0
  local http_code=""
  http_code="$(curl -sSL --connect-timeout 5 --max-time 8 --user-agent "hwp2x-semver-checks" -o "${tmp_index}" -w '%{http_code}' "${url}" 2>/dev/null)" || curl_exit=$?
  if [[ "${curl_exit}" -ne 0 ]]; then
    rm -f "${tmp_index}"
    echo "ERROR: failed to query crates.io sparse index (${url}, curl exit ${curl_exit}); refusing to fall back silently (set SEMVER_OFFLINE=1 to skip explicitly)." >&2
    exit 1
  fi

  case "${http_code}" in
    200)
      if ! command -v python3 >/dev/null 2>&1; then
        rm -f "${tmp_index}"
        echo "ERROR: python3 is required to parse crates.io sparse index responses." >&2
        exit 1
      fi
      local published=1
      if python3 - "${tmp_index}" <<'PY'
import json, pathlib, sys
for line in pathlib.Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace").splitlines():
    line = line.strip()
    if not line:
        continue
    try:
        rec = json.loads(line)
    except json.JSONDecodeError:
        continue
    if not rec.get("yanked", False):
        sys.exit(0)
sys.exit(1)
PY
      then
        published=0
      fi
      rm -f "${tmp_index}"
      return "${published}"
      ;;
    404)
      rm -f "${tmp_index}"
      return 1
      ;;
    *)
      rm -f "${tmp_index}"
      echo "ERROR: unexpected HTTP ${http_code} from crates.io sparse index (${url}); refusing to fall back silently (set SEMVER_OFFLINE=1 to skip explicitly)." >&2
      exit 1
      ;;
  esac
}

resolve_git_baseline() {
  if [[ -n "${OVERRIDE_BASELINE_REV}" ]]; then
    if git rev-parse --verify --quiet "${OVERRIDE_BASELINE_REV}^{commit}" >/dev/null; then
      printf '%s\t%s\n' "${OVERRIDE_BASELINE_REV}" "override (${OVERRIDE_BASELINE_REV})"
      return 0
    fi
    echo "ERROR: specified baseline rev '${OVERRIDE_BASELINE_REV}' is not a valid commit" >&2
    return 1
  fi

  local event_name="${GITHUB_EVENT_NAME:-}"
  local base_ref="${BASE_REF:-${GITHUB_BASE_REF:-}}"
  if [[ "${event_name}" == "pull_request" && -n "${base_ref}" ]]; then
    local pr_ref="origin/${base_ref}"
    if git rev-parse --verify --quiet "${pr_ref}^{commit}" >/dev/null; then
      printf '%s\t%s\n' "${pr_ref}" "pull_request base (${pr_ref})"
      return 0
    fi
  fi

  local latest_tag=""
  latest_tag="$(git tag --list 'v*' --sort=-v:refname | head -n 1 || true)"
  if [[ -n "${latest_tag}" ]] && git rev-parse --verify --quiet "${latest_tag}^{commit}" >/dev/null; then
    printf '%s\t%s\n' "${latest_tag}" "latest v* tag (${latest_tag})"
    return 0
  fi

  if [[ -f "${BASELINE_FILE}" ]]; then
    local file_rev=""
    file_rev="$(awk 'NF && $1 !~ /^#/ { print $1; exit }' "${BASELINE_FILE}")"
    if [[ ! "${file_rev}" =~ ^[0-9a-f]{40}$ ]]; then
      echo "ERROR: invalid 40-char baseline SHA in ${BASELINE_FILE}: '${file_rev}'" >&2
      return 1
    fi
    if ! git rev-parse --verify --quiet "${file_rev}^{commit}" >/dev/null; then
      echo "ERROR: baseline commit ${file_rev} not found in local git history (ensure fetch-depth: 0)" >&2
      return 1
    fi
    printf '%s\t%s\n' "${file_rev}" "${BASELINE_FILE} (${file_rev})"
    return 0
  fi

  if [[ "${PRINT_PLAN}" -eq 1 ]]; then
    printf '%s\t%s\n' "UNINITIALIZED" "pending v* tag or ${BASELINE_FILE}"
    return 0
  fi

  echo "ERROR: could not resolve git semver baseline (no PR base ref, no v* tag, and missing ${BASELINE_FILE})" >&2
  return 1
}

if is_published_on_crates_io "${CRATE_NAME}"; then
  MODE="crates-io"
  GIT_BASELINE_REF=""
  GIT_BASELINE_SOURCE="crates.io sparse index ($(sparse_index_url "${CRATE_NAME}"))"
  CMD=(cargo semver-checks check-release --package "${CRATE_NAME}" --only-explicit-features --release-type "${RELEASE_TYPE}")
else
  MODE="git-baseline"
  IFS=$'\t' read -r GIT_BASELINE_REF GIT_BASELINE_SOURCE < <(resolve_git_baseline)
  CMD=(cargo semver-checks check-release --package "${CRATE_NAME}" --only-explicit-features --release-type "${RELEASE_TYPE}" --baseline-rev "${GIT_BASELINE_REF}")
fi

if [[ "${PRINT_PLAN}" -eq 1 ]]; then
  echo "SEMVER_PLAN package=${CRATE_NAME} mode=${MODE} release_type=${RELEASE_TYPE} baseline=${GIT_BASELINE_SOURCE}"
  printf '  cmd=%s\n' "${CMD[*]}"
  exit 0
fi

if ! cargo semver-checks --version >/dev/null 2>&1; then
  echo "ERROR: cargo-semver-checks is not installed (install via: cargo install cargo-semver-checks --locked)" >&2
  exit 1
fi

echo ">>> [${MODE}] ${CMD[*]}"
"${CMD[@]}"
echo "SEMVER_CHECKS=PASS package=${CRATE_NAME} mode=${MODE} release_type=${RELEASE_TYPE}"
