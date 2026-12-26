#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT}"

PRINT_PLAN=0
RELEASE_TYPE="${SEMVER_RELEASE_TYPE:-auto}"
OVERRIDE_BASELINE_REV="${SEMVER_BASELINE_REV:-}"
BASELINE_FILE="docs/api/semver-baseline.txt"
CHANGELOG_FILE="CHANGELOG.md"
CRATE_NAME="hwp2x"

usage() {
  cat <<'EOF'
Usage: scripts/run_semver_checks.sh [--print-plan] [--release-type <auto|major|minor|patch>] [--baseline-rev <rev>]

Runs cargo-semver-checks against the single-crate hwp2x Rust library API
and enforces non-bypass SemVer + CHANGELOG.md governance:
  - Always runs cargo-semver-checks against the previous baseline commit or tag
    (never silently bypasses by comparing HEAD against itself).
  - Forbids in-place baseline advances in docs/api/semver-baseline.txt within the
    same X.Y.Z Cargo.toml version.
  - Requires a non-empty `## [<version>]` section containing `### Breaking Changes`
    in CHANGELOG.md for any intentional baseline advance or breaking version bump,
    and still executes cargo-semver-checks against the previous baseline.
  - When Cargo.toml version matches the baseline version, enforces `--release-type minor`
    (blocking unintentional breaking changes).
  - When Cargo.toml bumps a breaking version (e.g. 0.4.0 -> 0.5.0) with a matching
    `### Breaking Changes` section in CHANGELOG.md, validates using `--release-type major`.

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
  auto|major|minor|patch) ;;
  *)
    echo "ERROR: unsupported --release-type '${RELEASE_TYPE}' (expected auto|major|minor|patch)" >&2
    exit 2
    ;;
esac

read_cargo_version() {
  python3 - "$1" <<'PY'
import re, sys
text = sys.argv[1]
in_pkg = False
for line in text.splitlines():
    s = line.strip()
    if s.startswith("["):
        in_pkg = (s == "[package]")
        continue
    if in_pkg:
        m = re.match(r'^version\s*=\s*"([^"]+)"', s)
        if m:
            print(m.group(1))
            sys.exit(0)
sys.exit(1)
PY
}

require_changelog_entry() {
  local version="$1"
  local reason="$2"
  local require_breaking="${3:-0}"
  if [[ ! -f "${CHANGELOG_FILE}" ]]; then
    echo "ERROR: ${CHANGELOG_FILE} is missing (${reason})" >&2
    exit 1
  fi
  if ! python3 - "${CHANGELOG_FILE}" "${version}" "${require_breaking}" <<'PY'
import pathlib, re, sys
changelog = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
ver = re.escape(sys.argv[2])
require_breaking = sys.argv[3] == "1"
pattern = re.compile(rf"^##\s+\[{ver}\](?:\s+-.*)?$", re.MULTILINE)
m = pattern.search(changelog)
if not m:
    sys.exit(1)
rest = changelog[m.end():]
next_h = re.search(r"^##\s+", rest, re.MULTILINE)
body = rest[:next_h.start()] if next_h else rest
non_empty = [ln.strip() for ln in body.splitlines() if ln.strip() and not ln.strip().startswith("#")]
if len(non_empty) == 0:
    sys.exit(2)
if require_breaking:
    bm = re.search(r"^###\s+Breaking Changes\b.*$", body, re.MULTILINE)
    if not bm:
        sys.exit(3)
    brest = body[bm.end():]
    next_sub = re.search(r"^###\s+", brest, re.MULTILINE)
    bbody = brest[:next_sub.start()] if next_sub else brest
    b_lines = [ln.strip() for ln in bbody.splitlines() if ln.strip() and not ln.strip().startswith("#")]
    if len(b_lines) == 0:
        sys.exit(4)
sys.exit(0)
PY
  then
    if [[ "${require_breaking}" == "1" ]]; then
      echo "ERROR: ${reason} requires a non-empty '## [${version}]' section with a non-empty '### Breaking Changes' subsection in ${CHANGELOG_FILE}." >&2
    else
      echo "ERROR: ${reason} requires a non-empty '## [${version}]' section in ${CHANGELOG_FILE}." >&2
    fi
    exit 1
  fi
}

extract_baseline_sha_from_text() {
  awk 'NF && $1 !~ /^#/ { print $1; exit }'
}

resolve_previous_baseline_sha() {
  # Returns the prior baseline SHA if docs/api/semver-baseline.txt was modified in the
  # working tree, in the current PR relative to origin/<base_ref>, across the full
  # <compare_base>..HEAD branch range, or in HEAD relative to HEAD~1.
  local compare_base="${1:-}"
  if [[ ! -f "${BASELINE_FILE}" ]]; then
    return 1
  fi
  local prev_text=""
  if ! git diff --quiet HEAD -- "${BASELINE_FILE}" 2>/dev/null; then
    prev_text="$(git show "HEAD:${BASELINE_FILE}" 2>/dev/null || true)"
  else
    local event_name="${GITHUB_EVENT_NAME:-}"
    local base_ref="${BASE_REF:-${GITHUB_BASE_REF:-}}"
    if [[ "${event_name}" == "pull_request" && -n "${base_ref}" ]] && git rev-parse --verify --quiet "origin/${base_ref}^{commit}" >/dev/null; then
      if ! git diff --quiet "origin/${base_ref}" HEAD -- "${BASELINE_FILE}" 2>/dev/null; then
        prev_text="$(git show "origin/${base_ref}:${BASELINE_FILE}" 2>/dev/null || true)"
      fi
    elif [[ -n "${compare_base}" ]] && git rev-parse --verify --quiet "${compare_base}^{commit}" >/dev/null && ! git diff --quiet "${compare_base}" HEAD -- "${BASELINE_FILE}" 2>/dev/null; then
      prev_text="$(git show "${compare_base}:${BASELINE_FILE}" 2>/dev/null || true)"
    elif git rev-parse --verify --quiet "HEAD~1^{commit}" >/dev/null; then
      if ! git diff --quiet HEAD~1 HEAD -- "${BASELINE_FILE}" 2>/dev/null; then
        prev_text="$(git show "HEAD~1:${BASELINE_FILE}" 2>/dev/null || true)"
      fi
    fi
  fi
  if [[ -z "${prev_text}" ]]; then
    return 1
  fi
  local prev_sha=""
  prev_sha="$(printf '%s\n' "${prev_text}" | extract_baseline_sha_from_text)"
  if [[ "${prev_sha}" =~ ^[0-9a-f]{40}$ ]] && git rev-parse --verify --quiet "${prev_sha}^{commit}" >/dev/null; then
    printf '%s\n' "${prev_sha}"
    return 0
  fi
  return 1
}

is_breaking_version_bump() {
  python3 - "$1" "$2" <<'PY'
import sys
def parse(v):
    core = v.split("-", 1)[0].split("+", 1)[0]
    parts = [int(x) for x in core.split(".")[:3]]
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts)
b = parse(sys.argv[1])
c = parse(sys.argv[2])
# Pre-1.0: minor bump (0.x -> 0.y, y > x) or major bump (0 -> 1+) is breaking.
# Post-1.0: major bump (x -> y, y > x) is breaking.
if c[0] > b[0] or (b[0] == 0 and c[0] == 0 and c[1] > b[1]):
    sys.exit(0)
sys.exit(1)
PY
}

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

  local head_sha=""
  head_sha="$(git rev-parse HEAD 2>/dev/null || true)"
  local candidate_tag=""
  while IFS= read -r candidate_tag; do
    [[ -z "${candidate_tag}" ]] && continue
    local tag_sha=""
    tag_sha="$(git rev-parse --verify --quiet "${candidate_tag}^{commit}" 2>/dev/null || true)"
    if [[ -n "${tag_sha}" && "${tag_sha}" != "${head_sha}" ]]; then
      printf '%s\t%s\n' "${candidate_tag}" "previous v* tag (${candidate_tag} @ ${tag_sha:0:12})"
      return 0
    fi
  done < <(git tag --list 'v*' --sort=-v:refname || true)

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

CURRENT_VERSION="$(read_cargo_version "$(cat Cargo.toml)")"

if is_published_on_crates_io "${CRATE_NAME}"; then
  MODE="crates-io"
  GIT_BASELINE_REF=""
  GIT_BASELINE_SOURCE="crates.io sparse index ($(sparse_index_url "${CRATE_NAME}"))"
  EFFECTIVE_RELEASE_TYPE="${RELEASE_TYPE}"
  if [[ "${EFFECTIVE_RELEASE_TYPE}" == "auto" ]]; then
    EFFECTIVE_RELEASE_TYPE="minor"
  fi
  CMD=(cargo semver-checks check-release --package "${CRATE_NAME}" --only-explicit-features --release-type "${EFFECTIVE_RELEASE_TYPE}")
else
  MODE="git-baseline"
  IFS=$'\t' read -r GIT_BASELINE_REF GIT_BASELINE_SOURCE < <(resolve_git_baseline)

  if [[ "${GIT_BASELINE_REF}" != "UNINITIALIZED" ]]; then
    HEAD_SHA="$(git rev-parse HEAD)"
    BASELINE_SHA="$(git rev-parse "${GIT_BASELINE_REF}^{commit}")"

    # Guard 1: Refuse silent same-commit bypass (baseline must be strictly prior to HEAD).
    if [[ "${BASELINE_SHA}" == "${HEAD_SHA}" ]]; then
      echo "ERROR: refusing same-commit semver baseline bypass (baseline ${BASELINE_SHA} == HEAD ${HEAD_SHA}); pin a prior release commit or tag." >&2
      exit 1
    fi

    # Guard 2: Inspect any modification of docs/api/semver-baseline.txt (dirty working tree,
    # PR diff, full baseline..HEAD commit range, or HEAD commit). Forbid in-place advances
    # within the same X.Y.Z version, require `### Breaking Changes` in CHANGELOG.md on
    # version bumps, and ALWAYS run cargo-semver-checks against the previous baseline commit.
    CURRENT_FILE_SHA=""
    if [[ -f "${BASELINE_FILE}" ]]; then
      CURRENT_FILE_SHA="$(extract_baseline_sha_from_text < "${BASELINE_FILE}" || true)"
    fi
    PREV_BASELINE_SHA="$(resolve_previous_baseline_sha "${BASELINE_SHA}" || true)"
    if [[ -n "${PREV_BASELINE_SHA}" && "${PREV_BASELINE_SHA}" != "${CURRENT_FILE_SHA}" ]]; then
      PREV_CARGO="$(git show "${PREV_BASELINE_SHA}:Cargo.toml" 2>/dev/null || true)"
      PREV_VERSION=""
      if [[ -n "${PREV_CARGO}" ]]; then
        PREV_VERSION="$(read_cargo_version "${PREV_CARGO}" || true)"
      fi
      if [[ -n "${PREV_VERSION}" && "${CURRENT_VERSION}" == "${PREV_VERSION}" ]]; then
        echo "ERROR: forbidden in-place semver baseline advance in ${BASELINE_FILE} within version ${CURRENT_VERSION} (${PREV_BASELINE_SHA} -> ${CURRENT_FILE_SHA}); bump Cargo.toml version first." >&2
        exit 1
      fi
      require_changelog_entry "${CURRENT_VERSION}" "semver baseline advance (${PREV_VERSION:-unknown} -> ${CURRENT_VERSION})" "1"
      if [[ "${BASELINE_SHA}" == "${CURRENT_FILE_SHA}" ]]; then
        GIT_BASELINE_REF="${PREV_BASELINE_SHA}"
        GIT_BASELINE_SOURCE="previous ${BASELINE_FILE} (${PREV_BASELINE_SHA}; advance to ${CURRENT_FILE_SHA} audited)"
        BASELINE_SHA="${PREV_BASELINE_SHA}"
      fi
    fi
  fi

  BASELINE_CARGO="$(git show "${GIT_BASELINE_REF}:Cargo.toml" 2>/dev/null || true)"
  BASELINE_VERSION=""
  if [[ -n "${BASELINE_CARGO}" ]]; then
    BASELINE_VERSION="$(read_cargo_version "${BASELINE_CARGO}" || true)"
  fi

  # Guard 3: Enforce CHANGELOG.md governance on version changes (requiring
  # `### Breaking Changes` for any breaking version bump).
  if [[ -n "${BASELINE_VERSION}" && "${CURRENT_VERSION}" != "${BASELINE_VERSION}" ]]; then
    if is_breaking_version_bump "${BASELINE_VERSION}" "${CURRENT_VERSION}"; then
      require_changelog_entry "${CURRENT_VERSION}" "breaking version bump ${BASELINE_VERSION} -> ${CURRENT_VERSION}" "1"
    else
      require_changelog_entry "${CURRENT_VERSION}" "version change ${BASELINE_VERSION} -> ${CURRENT_VERSION}" "0"
    fi
  fi

  EFFECTIVE_RELEASE_TYPE="${RELEASE_TYPE}"
  if [[ "${EFFECTIVE_RELEASE_TYPE}" == "auto" ]]; then
    if [[ -n "${BASELINE_VERSION}" ]] && is_breaking_version_bump "${BASELINE_VERSION}" "${CURRENT_VERSION}"; then
      EFFECTIVE_RELEASE_TYPE="major"
    else
      EFFECTIVE_RELEASE_TYPE="minor"
    fi
  fi
  CMD=(cargo semver-checks check-release --package "${CRATE_NAME}" --only-explicit-features --release-type "${EFFECTIVE_RELEASE_TYPE}" --baseline-rev "${GIT_BASELINE_REF}")
fi

if [[ "${PRINT_PLAN}" -eq 1 ]]; then
  echo "SEMVER_PLAN package=${CRATE_NAME} version=${CURRENT_VERSION} mode=${MODE} release_type=${EFFECTIVE_RELEASE_TYPE} baseline=${GIT_BASELINE_SOURCE}"
  printf '  cmd=%s\n' "${CMD[*]}"
  exit 0
fi

if ! cargo semver-checks --version >/dev/null 2>&1; then
  echo "ERROR: cargo-semver-checks is not installed (install via: cargo install cargo-semver-checks --locked)" >&2
  exit 1
fi

echo ">>> [${MODE}] version=${CURRENT_VERSION} (baseline=${BASELINE_VERSION:-crates.io}) release_type=${EFFECTIVE_RELEASE_TYPE}"
echo ">>> ${CMD[*]}"
"${CMD[@]}"
echo "SEMVER_CHECKS=PASS package=${CRATE_NAME} version=${CURRENT_VERSION} mode=${MODE} release_type=${EFFECTIVE_RELEASE_TYPE}"
