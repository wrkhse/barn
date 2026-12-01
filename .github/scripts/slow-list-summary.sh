#!/usr/bin/env bash
# Checks a captured nextest log against the extracted slow list and prints the
# Summary line. nextest writes the slow count as "(1 slow)"; a log may also
# carry it bare as "2 slow", and both are accepted. The count is tests, while
# the list has one line per slow test per elapsed period (a 30s test appears at
# >10s, >20s and >30s), so the count is never compared with the number of
# lines: a non-zero count requires a non-empty list, which is the invariant
# that catches a broken extractor.
set -euo pipefail

: "${1:?usage: slow-list-summary.sh <nextest log> <slow list>}"
: "${2:?usage: slow-list-summary.sh <nextest log> <slow list>}"

log=$1
list=$2
summary=$(grep -E '^[[:space:]]*Summary' -- "$log" | tail -n 1 || true)
if [ -z "$summary" ]; then
  printf '%s\n' '::error::the nextest summary is missing; the slow list cannot be checked' >&2
  exit 1
fi
slow=$(printf '%s\n' "$summary" | sed -n 's/.*[( ]\([0-9][0-9]*\) slow[),].*/\1/p')
slow=${slow:-0}
if [ "$slow" -ne 0 ] && [ ! -s "$list" ]; then
  printf '::error::nextest reported %s slow tests but the extractor produced no lines\n' "$slow" >&2
  exit 1
fi
printf '%s\n' "$summary"
