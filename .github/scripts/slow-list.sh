#!/usr/bin/env bash
# Prints the exact lines nextest marks SLOW in a captured run log, and nothing
# else: the nightly slow list is this output. nextest writes one line per test
# that passes the profile's slow-timeout period, with the status right-aligned
# before the elapsed time, so the pattern is anchored on that shape; a run
# summary or captured test output never matches it.
set -euo pipefail

: "${1:?usage: slow-list.sh <nextest log>}"

# grep exits 1 when no test was slow, which is a valid list rather than an error.
grep -E '^[[:space:]]*SLOW \[[> ] *[0-9]+\.[0-9]+s\] ' -- "$1" || true
