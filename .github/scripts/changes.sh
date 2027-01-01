#!/usr/bin/env bash
set -euo pipefail

if (($# != 2)); then
  echo "usage: .github/scripts/changes.sh <base> <head>" >&2
  exit 2
fi
base=$1
head=$2

if ! git cat-file -e "$base^{commit}" 2>/dev/null; then
  echo "unknown base revision: $base" >&2
  exit 1
fi
if ! git cat-file -e "$head^{commit}" 2>/dev/null; then
  echo "unknown head revision: $head" >&2
  exit 1
fi

docs_only=true
seen=0
while IFS= read -r -d '' path; do
  seen=1
  case "$path" in
    README.md|docs/*|config/styles/*|config/.vale.ini|config/typos.toml) ;;
    *) docs_only=false ;;
  esac
done < <(git diff --name-only --no-renames -z "$base" "$head")

if ((seen == 0)); then
  docs_only=false
fi

if [[ $docs_only == true ]]; then
  result=true
else
  result=false
fi

if [[ -n ${GITHUB_OUTPUT:-} ]]; then
  printf 'docs_only=%s\n' "$result" >> "$GITHUB_OUTPUT"
fi
printf 'docs_only=%s\n' "$result"
