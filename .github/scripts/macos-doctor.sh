#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"
tmp=${RUNNER_TEMP:-${TMPDIR:-/tmp}}

set +e
nix run .#anix -- doctor --json > "$tmp/doctor.json"
code=$?
set -e
# A bare checkout has no local/secrets, which doctor reports as a
# human step (exit 3), not a failure. Fail only on a failed check.
if [ "$code" -ne 0 ] && [ "$code" -ne 3 ]; then
  cat "$tmp/doctor.json"
  exit "$code"
fi
jq -e 'all(.checks[]; .status != "fail")' "$tmp/doctor.json" >/dev/null
jq -r '.checks[] | "\(.status)\t\(.id)\t\(.summary)"' "$tmp/doctor.json"
