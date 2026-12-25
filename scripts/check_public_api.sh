#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

SNAPSHOT_FILE="${PUBLIC_API_SNAPSHOT:-$ROOT/api/public-api.txt}"
TOOLCHAIN="${PUBLIC_API_TOOLCHAIN:-nightly-2026-12-01}"
UPDATE=0

usage() {
  cat <<'EOF'
Usage: scripts/check_public_api.sh [--update]

Verifies the core library public API (`--no-default-features`) against the
committed snapshot at `api/public-api.txt` using `cargo-public-api`.

Options:
  --update    Regenerate `api/public-api.txt` from the current source tree.
  -h, --help  Show this help message.

Environment:
  PUBLIC_API_TOOLCHAIN  Rust nightly toolchain for rustdoc JSON (default: nightly-2026-12-01)
  PUBLIC_API_SNAPSHOT   Snapshot file path (default: api/public-api.txt)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --update)
      UPDATE=1
      shift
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

if ! cargo public-api --version >/dev/null 2>&1; then
  echo "ERROR: cargo-public-api is not installed." >&2
  echo "Install it with: cargo install --locked cargo-public-api --version 0.53.0" >&2
  echo "  (or on macOS: brew install cargo-public-api)" >&2
  exit 1
fi

if ! rustup toolchain list | awk -v tc="$TOOLCHAIN" '($1 == tc || index($1, tc "-") == 1) { found = 1 } END { exit(found ? 0 : 1) }'; then
  echo "ERROR: Required Rust nightly toolchain '${TOOLCHAIN}' is not installed." >&2
  echo "Install it with: rustup toolchain install ${TOOLCHAIN} --profile minimal" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT
GENERATED="$TMP_DIR/public-api.txt"

echo "Generating public API snapshot (--no-default-features, toolchain=${TOOLCHAIN})..."
cargo +"$TOOLCHAIN" public-api \
  --manifest-path "$ROOT/Cargo.toml" \
  --no-default-features \
  --omit blanket-impls,auto-trait-impls \
  --color never \
  > "$GENERATED"

if [[ ! -s "$GENERATED" ]]; then
  echo "ERROR: Generated public API snapshot is empty." >&2
  exit 1
fi

LINE_COUNT="$(wc -l < "$GENERATED" | tr -d ' ')"

if [[ "$UPDATE" -eq 1 ]]; then
  mkdir -p "$(dirname "$SNAPSHOT_FILE")"
  cp "$GENERATED" "$SNAPSHOT_FILE"
  echo "Updated ${SNAPSHOT_FILE} (${LINE_COUNT} lines)."
  exit 0
fi

if [[ ! -f "$SNAPSHOT_FILE" ]]; then
  echo "ERROR: Snapshot file not found: ${SNAPSHOT_FILE}" >&2
  echo "Generate it with: ./scripts/check_public_api.sh --update" >&2
  exit 1
fi

if diff -u "$SNAPSHOT_FILE" "$GENERATED"; then
  echo "Public API snapshot matches ${SNAPSHOT_FILE} (${LINE_COUNT} lines)."
else
  echo "" >&2
  echo "ERROR: Public API changed relative to ${SNAPSHOT_FILE}!" >&2
  echo "If this change is intentional (and SemVer-compatible), run:" >&2
  echo "  ./scripts/check_public_api.sh --update" >&2
  echo "and review the diff in api/public-api.txt before committing." >&2
  exit 1
fi
