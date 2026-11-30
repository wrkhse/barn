#!/usr/bin/env bash
set -euo pipefail

# Named offline fixture for the test-macos infrastructure-skip classification.
# It checks the workflow wiring and drives the classifier with synthetic jobs
# JSON. No network, no gh, no process signals; every write is under $tmp.
root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
check="$root/.github/workflows/check.yml"
classifier="$root/.github/scripts/classify-macos-outcome.sh"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

die() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

has_line() {
  grep -Fxq -- "$2" "$1"
}

[ -f "$check" ] || die 'check.yml is missing'
[ -f "$classifier" ] || die 'classify-macos-outcome.sh is missing'

job_block() {
  awk -v want="$1" '
    $0 == "  " want ":" { in_job = 1; print; next }
    in_job && /^  [A-Za-z0-9_-]+:$/ { exit }
    in_job { print }
  ' "$2"
}

# A. Workflow wiring: no blanket skip, a bounded classifier job, real macOS tests.
if grep -Fq -- 'continue-on-error' "$check"; then
  die 'check.yml contains continue-on-error; the skip must never be blanket'
fi

skip_block=$(job_block test-macos-infra-skip "$check")
[ -n "$skip_block" ] || die 'test-macos-infra-skip job is missing'
for required in 'needs: [test-macos]' 'if: always()' 'actions: read' \
  '.github/scripts/classify-macos-outcome.sh' 'runs-on: ubuntu-latest'; do
  grep -Fq -- "$required" <<< "$skip_block" \
    || die "test-macos-infra-skip block is missing: $required"
done
if grep -Eq '^[[:space:]]*(for|while)[[:space:]]' <<< "$skip_block"; then
  die 'test-macos-infra-skip block contains a retry loop'
fi
printf '%s\n' 'ok: classifier job is bounded, non-required and has no blanket skip'

macos_block=$(job_block test-macos "$check")
[ -n "$macos_block" ] || die 'test-macos job is missing'
for required in 'runs-on: macos-15' \
  'cargo nextest run --workspace --locked --features barn/test-fixtures' \
  'cargo test --doc --workspace --locked'; do
  grep -Fq -- "$required" <<< "$macos_block" \
    || die "test-macos block is missing: $required"
done
if grep -Eq '^    if:' <<< "$macos_block"; then
  die 'test-macos has a job-level if:'
fi
if grep -Fq -- 'continue-on-error' <<< "$macos_block"; then
  die 'test-macos contains continue-on-error'
fi
printf '%s\n' 'ok: test-macos still runs the real macOS tests unconditionally'

# B. Drive the offline classifier with synthetic jobs JSON.
skip_name='test-macos infrastructure skip: verified zero-step runner-less cancellation (runner_id 0, 0 steps)'
notice_line="::notice::$skip_name"
named_line="named skip: $skip_name"
CASE_RC=0

classify() {
  : > "$tmp/output"
  : > "$tmp/summary"
  set +e
  JOB_NAME=test-macos GITHUB_OUTPUT="$tmp/output" GITHUB_STEP_SUMMARY="$tmp/summary" \
    bash "$classifier" "$1" > "$tmp/case.out" 2>&1
  CASE_RC=$?
  set -e
}

# (a) verified zero-step runner-less cancellation emits the named skip.
printf '%s\n' '{"jobs":[{"name":"test-macos","status":"completed","conclusion":"cancelled","runner_id":0,"steps":[]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 0 ] || die "verified cancellation exited $CASE_RC, expected 0"
has_line "$tmp/case.out" "$notice_line" || die 'verified cancellation missing the exact notice line'
has_line "$tmp/case.out" "$named_line" || die 'verified cancellation missing the named skip line'
has_line "$tmp/output" 'infra_skip=true' || die 'verified cancellation did not write infra_skip=true'
grep -Fq -- "$skip_name" "$tmp/summary" || die 'verified cancellation summary has no named skip'
printf '%s\n' 'ok: verified zero-step cancellation emits the named skip'

# (b) success is green-by-default, with no notice or skip output.
printf '%s\n' '{"jobs":[{"name":"test-macos","status":"completed","conclusion":"success","runner_id":123,"steps":[{"name":"nextest","conclusion":"success"}]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 0 ] || die "success exited $CASE_RC, expected 0"
if grep -Fq -- '::notice::' "$tmp/case.out"; then
  die 'success emitted a notice'
fi
if has_line "$tmp/output" 'infra_skip=true'; then
  die 'success wrote infra_skip=true'
fi
grep -Fq -- 'no infrastructure skip' "$tmp/case.out" || die 'success did not report no infrastructure skip'
printf '%s\n' 'ok: success is green-by-default with no named skip'

# (c) a real macOS test failure is never eligible.
printf '%s\n' '{"jobs":[{"name":"test-macos","status":"completed","conclusion":"failure","runner_id":123,"steps":[{"name":"nextest","conclusion":"failure"}]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 1 ] || die "real failure exited $CASE_RC, expected 1"
has_line "$tmp/case.out" '::error::real test-macos failure; not eligible for an infrastructure skip' \
  || die 'real failure did not emit the exact named error'
if grep -Fq -- '::notice::' "$tmp/case.out"; then die 'real failure emitted a notice'; fi
if has_line "$tmp/output" 'infra_skip=true'; then die 'real failure wrote infra_skip=true'; fi
printf '%s\n' 'ok: a real macOS test failure is not eligible for the skip'

# (d) cancelled with a runner and steps is not verified.
printf '%s\n' '{"jobs":[{"name":"test-macos","status":"completed","conclusion":"cancelled","runner_id":123,"steps":[{},{},{}]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 1 ] || die "runner-backed cancellation exited $CASE_RC, expected 1"
grep -Fq -- 'not a verified zero-step runner-less cancellation' "$tmp/case.out" || die 'unverified shape was not named'
grep -Fq -- 'runner_id=123' "$tmp/case.out" || die 'error did not name runner_id 123'
grep -Fq -- 'steps=3' "$tmp/case.out" || die 'error did not name 3 steps'
if grep -Fq -- '::notice::' "$tmp/case.out"; then die 'unverified cancellation emitted a notice'; fi
printf '%s\n' 'ok: a cancelled job with a runner is not a verified skip'

# (e) cancelled with runner 0 but one step is not verified.
printf '%s\n' '{"jobs":[{"name":"test-macos","status":"completed","conclusion":"cancelled","runner_id":0,"steps":[{}]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 1 ] || die "one-step cancellation exited $CASE_RC, expected 1"
grep -Fq -- 'steps=1' "$tmp/case.out" || die 'error did not name the one step'
if grep -Fq -- '::notice::' "$tmp/case.out"; then die 'one-step cancellation emitted a notice'; fi
printf '%s\n' 'ok: a cancelled job with a step is not a verified skip'

# (f) the job must be present.
printf '%s\n' '{"jobs":[{"name":"fmt","status":"completed","conclusion":"success","runner_id":0,"steps":[]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 1 ] || die "missing job exited $CASE_RC, expected 1"
grep -Fq -- 'found 0' "$tmp/case.out" || die 'missing job error did not name the count'
if grep -Fq -- '::notice::' "$tmp/case.out"; then die 'missing job emitted a notice'; fi
printf '%s\n' 'ok: a missing test-macos job is rejected'

# (g) the job must be unique.
printf '%s\n' '{"jobs":[{"name":"test-macos","conclusion":"cancelled"},{"name":"test-macos","conclusion":"cancelled"}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 1 ] || die "duplicate jobs exited $CASE_RC, expected 1"
grep -Fq -- 'found 2' "$tmp/case.out" || die 'duplicate job error did not name the count'
if grep -Fq -- '::notice::' "$tmp/case.out"; then die 'duplicate jobs emitted a notice'; fi
printf '%s\n' 'ok: duplicate test-macos jobs are rejected'

# (h) a null runner_id is not verified.
printf '%s\n' '{"jobs":[{"name":"test-macos","status":"completed","conclusion":"cancelled","runner_id":null,"steps":[]}]}' > "$tmp/jobs.json"
classify "$tmp/jobs.json"
[ "$CASE_RC" -eq 1 ] || die "null runner_id exited $CASE_RC, expected 1"
if grep -Fq -- '::notice::' "$tmp/case.out"; then die 'null runner_id emitted a notice'; fi
printf '%s\n' 'ok: a null runner_id is not a verified skip'

# (i) a missing jobs JSON file is a named failure.
classify "$tmp/no-such-file.json"
[ "$CASE_RC" -eq 1 ] || die "missing JSON file exited $CASE_RC, expected 1"
grep -Fq -- "jobs JSON $tmp/no-such-file.json is missing" "$tmp/case.out" \
  || die 'missing JSON file error was not named'
printf '%s\n' 'ok: a missing jobs JSON file is rejected'

printf '%s\n' 'ok: named infrastructure-skip fixtures pass'
