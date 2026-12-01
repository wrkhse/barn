#!/usr/bin/env bash
# Prints the exact lines nextest marks SLOW in a captured run log, and nothing
# else: the nightly slow list is this output. nextest writes one line per test
# that passes the profile's slow-timeout period, with the status right-aligned
# before the elapsed time, so the pattern is anchored on that shape; a run
# summary never matches it, and a captured test line would have to reproduce
# the status column exactly to slip in.
set -euo pipefail

: "${1:?usage: slow-list.sh <nextest log>}"

# grep exits 1 when no test was slow, which is a valid empty list. Any other
# non-zero status means the log could not be read, and that must fail the job
# rather than publish an empty list as a successful report.
status=0
grep -E '^[[:space:]]*SLOW \[[> ] *[0-9]+\.[0-9]+s\] ' -- "$1" || status=$?
if [ "$status" -eq 1 ]; then
  exit 0
fi
exit "$status"
