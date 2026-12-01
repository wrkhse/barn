#!/usr/bin/env bash
# Named offline fixture for the nightly slow list: the shipped extractor prints
# exactly the SLOW lines nextest emits and nothing else. No network, no
# installs, nothing outside $tmp.
set -euo pipefail

root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
extract="$root/.github/scripts/slow-list.sh"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

die() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

[ -f "$extract" ] || die 'slow-list.sh is missing'

# A captured nextest log: a fast test, two slow ones (the first still running
# past its second period), and the decoys that must not reach the list,
# including captured test output shaped like a status line.
cat > "$tmp/nextest.log" <<'LOG'
        PASS [   0.031s] barn::cli::a_fast_test
        SLOW [> 10.000s] barn::cli::a_launched_stall_serves_one_host_connection
        PASS [   0.044s] barn::supervisor::a_test_named_SLOW_but_fast
  a stall logged SLOW [> 10.000s] while starting
        SLOW [] a test logged this
        SLOW [ ] a test logged this
        SLOW [  20.043s] barn-exec::main::barn_restarts_a_crashed_child
     Summary [  20.048s] 4 tests run: 4 passed, 2 slow, 0 skipped
LOG
cat > "$tmp/expected" <<'EXPECTED'
        SLOW [> 10.000s] barn::cli::a_launched_stall_serves_one_host_connection
        SLOW [  20.043s] barn-exec::main::barn_restarts_a_crashed_child
EXPECTED

if ! bash "$extract" "$tmp/nextest.log" > "$tmp/actual"; then
  die 'the extractor failed on a log with slow tests'
fi
if ! diff -u "$tmp/expected" "$tmp/actual" > "$tmp/diff"; then
  cat "$tmp/diff" >&2
  die 'the slow list is not exactly the SLOW lines'
fi
printf '%s\n' 'ok: the slow list is exactly the SLOW lines nextest prints'

# A line captured from the real nightly run: nextest puts its divider between
# the status column and the test name, and the extractor must keep the line
# byte for byte, divider included.
cat > "$tmp/real.log" <<'REAL'
        SLOW [> 10.000s] (───────) barn::supervisor supervision_replaces_an_unhealthy_child_and_checks_the_replacement
REAL
cat > "$tmp/real.expected" <<'REAL_EXPECTED'
        SLOW [> 10.000s] (───────) barn::supervisor supervision_replaces_an_unhealthy_child_and_checks_the_replacement
REAL_EXPECTED
if ! bash "$extract" "$tmp/real.log" > "$tmp/real.actual"; then
  die 'the extractor failed on a real captured nextest line'
fi
if ! diff -u "$tmp/real.expected" "$tmp/real.actual" > "$tmp/real.diff"; then
  cat "$tmp/real.diff" >&2
  die 'a real captured nextest line was not extracted exactly'
fi
printf '%s\n' 'ok: a real captured nextest SLOW line is extracted exactly'

# A clean run lists nothing and still succeeds.
cat > "$tmp/clean.log" <<'LOG'
        PASS [   0.031s] barn::cli::a_fast_test
        PASS [   0.044s] barn::supervisor::a_test_named_SLOW_but_fast
  a stall logged SLOW [> 10.000s] while starting
        SLOW [] a test logged this
     Summary [   0.075s] 2 tests run: 2 passed, 0 slow, 0 skipped
LOG
if ! bash "$extract" "$tmp/clean.log" > "$tmp/clean.actual"; then
  die 'the extractor failed on a clean log'
fi
if [ -s "$tmp/clean.actual" ]; then
  cat "$tmp/clean.actual" >&2
  die 'a clean log produced slow-list lines'
fi
printf '%s\n' 'ok: a clean log produces an empty slow list and exits 0'

# A missing or unreadable log must fail, not publish an empty list as success.
set +e
bash "$extract" "$tmp/missing.log" > "$tmp/missing.actual" 2> "$tmp/missing.err"
missing_rc=$?
set -e
[ "$missing_rc" -eq 2 ] || die "a missing log exited $missing_rc, expected grep's 2"
[ ! -s "$tmp/missing.actual" ] || die 'a missing log produced slow-list output'
[ -s "$tmp/missing.err" ] || die 'a missing log produced no diagnostic'
printf '%s\n' 'ok: a missing log fails instead of publishing an empty list'
