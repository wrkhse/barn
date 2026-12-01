#!/usr/bin/env bash
set -euo pipefail

# Named offline fixture for the reduced required set: the PR keeps only the
# essential gates (fmt, clippy, test, deny, mutants), nightly keeps msrv/docs
# and the full mutant fan-out, and no AI review job remains. No network, no
# installs, no processes outside $tmp.
root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
check="$root/.github/workflows/check.yml"
nightly="$root/.github/workflows/nightly.yml"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

die() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

[ -f "$check" ]   || die 'check.yml is missing'
[ -f "$nightly" ] || die 'nightly.yml is missing'

has_line() {
  grep -Fxq -- "$2" "$1"
}

# Top-level job keys: two-space-indented keys under jobs:, nothing nested.
job_keys() {
  awk '
    /^jobs:/ { in_jobs = 1; next }
    in_jobs && /^  [A-Za-z0-9_-]+:$/ {
      key = $0
      sub(/^  /, "", key)
      sub(/:$/, "", key)
      print key
    }
  ' "$1"
}

job_block() {
  awk -v want="$1" '
    $0 == "  " want ":" { in_job = 1; print; next }
    in_job && /^  [A-Za-z0-9_-]+:$/ { exit }
    in_job { print }
  ' "$2"
}

# 1. The PR job set is exactly the reduced set.
job_keys "$check" | LC_ALL=C sort > "$tmp/jobs.actual"
printf '%s\n' clippy deny fmt linux-nonddebian mutants test \
  test-macos test-macos-infra-skip \
  | LC_ALL=C sort > "$tmp/jobs.expected"
if ! diff -u "$tmp/jobs.expected" "$tmp/jobs.actual" > "$tmp/jobs.diff"; then
  cat "$tmp/jobs.diff" >&2
  die 'PR job set is not the reduced set'
fi
for absent in msrv docs mutants-shard review review-fixtures-macos; do
  if has_line "$tmp/jobs.actual" "$absent"; then
    die "PR job set still contains $absent"
  fi
done
if grep -Fq -- 'review-fixtures (macos-latest)' "$check"; then
  die 'check.yml still names review-fixtures (macos-latest)'
fi
# All five required contexts still appear as job keys or a job block name,
# and the new classification job is deliberately not one of them.
for name in fmt clippy test mutants deny; do
  has_line "$tmp/jobs.actual" "$name" || die "required context $name is no longer a job key"
done
classify_block=$(job_block test-macos-infra-skip "$check")
[ -n "$classify_block" ] || die 'classification job is missing'
grep -Fq -- 'name: test-macos infrastructure classification (non-required)' <<< "$classify_block" \
  || die 'classification job is not marked non-required'
printf '%s\n' 'ok: five required contexts remain; classification is not one of them'
printf '%s\n' 'ok: PR required contexts are fmt, clippy, test, mutants, deny'

# 2. Nightly keeps the gates the PR drops, on schedule and by dispatch.
triggers=$(awk '
  /^on:/ { in_on = 1; next }
  /^jobs:/ { exit }
  in_on { print }
' "$nightly")
grep -Fq -- 'schedule:' <<< "$triggers" \
  || die 'nightly has no schedule: trigger'
grep -Fq -- 'workflow_dispatch:' <<< "$triggers" \
  || die 'nightly has no workflow_dispatch: trigger'
job_keys "$nightly" | LC_ALL=C sort > "$tmp/nightly.jobs"
while IFS= read -r key; do
  has_line "$tmp/nightly.jobs" "$key" || die "nightly job $key is missing"
done <<'KEYS'
msrv
docs
mutants-full-shard
mutants-full
KEYS
if has_line "$tmp/nightly.jobs" review; then
  die 'nightly still has a review job'
fi
while IFS= read -r key; do
  block=$(job_block "$key" "$nightly")
  [ -n "$block" ] || die "nightly job $key has no block"
  grep -Eq '^[[:space:]]*(-[[:space:]]+)?run:' <<< "$block" \
    || die "nightly job $key has no run: line"
done <<'KEYS'
msrv
docs
mutants-full-shard
mutants-full
KEYS
printf '%s\n' \
  'ok: nightly jobs msrv, docs and the four-shard mutant fan-out are scheduled and dispatchable'

printf '%s\n' 'ok: reduced required-set gate fixtures pass'
