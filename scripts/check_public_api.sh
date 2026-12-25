#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ $# -eq 0 ]]; then
  exec python3 "${ROOT}/scripts/public_api_snapshot.py" --check
fi
exec python3 "${ROOT}/scripts/public_api_snapshot.py" "$@"
