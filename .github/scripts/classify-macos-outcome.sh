#!/usr/bin/env bash
set -euo pipefail

# Named offline classifier for the non-required test-macos outcome. The caller
# fetches the jobs JSON; this script never touches the network. The only skip
# accepted is a verified zero-step, runner-less cancellation.
SKIP_NAME='test-macos infrastructure skip: verified zero-step runner-less cancellation (runner_id 0, 0 steps)'
JOB_NAME=${JOB_NAME:-test-macos}

fail() {
  printf '::error::%s\n' "$1"
  exit 1
}

[ "$#" -eq 1 ] || fail 'test-macos classification failed: expected one jobs JSON path'
jobs_json=$1
[ -f "$jobs_json" ] || fail "test-macos classification failed: jobs JSON $jobs_json is missing"

if ! jq -s -e 'all(.[]; type == "object" and (.jobs | type) == "array")' "$jobs_json" > /dev/null 2>&1; then
  fail 'test-macos classification failed: jobs JSON is not an object with a jobs array'
fi

count=$(jq -s -r --arg name "$JOB_NAME" '[.[].jobs[] | select(.name == $name)] | length' "$jobs_json")
[ "$count" = "1" ] || fail "test-macos classification failed: expected exactly one job named $JOB_NAME, found $count"

conclusion=$(jq -s -r --arg name "$JOB_NAME" '.[].jobs[] | select(.name == $name) | if (.conclusion | type) == "string" then .conclusion else "missing" end' "$jobs_json")
status=$(jq -s -r --arg name "$JOB_NAME" '.[].jobs[] | select(.name == $name) | if (.status | type) == "string" then .status else "missing" end' "$jobs_json")
runner_id=$(jq -s -r --arg name "$JOB_NAME" '.[].jobs[] | select(.name == $name) | if has("runner_id") then (.runner_id | tostring) else "missing" end' "$jobs_json")
steps=$(jq -s -r --arg name "$JOB_NAME" '.[].jobs[] | select(.name == $name) | if (.steps | type) == "array" then (.steps | length | tostring) else "missing" end' "$jobs_json")

case "$conclusion" in
  success)
    printf 'ok: test-macos completed successfully; no infrastructure skip\n'
    exit 0
    ;;
  failure)
    fail 'real test-macos failure; not eligible for an infrastructure skip'
    ;;
  cancelled)
    if [ "$status" = "completed" ] && [ "$runner_id" = "0" ] && [ "$steps" = "0" ]; then
      printf '::notice::%s\n' "$SKIP_NAME"
      printf 'named skip: %s\n' "$SKIP_NAME"
      if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        {
          printf '## %s\n\n' "$SKIP_NAME"
          printf 'test-macos finished cancelled with runner_id = 0 and zero steps: no macOS runner was assigned; this is a named infrastructure skip, not a test result.\n'
        } >> "$GITHUB_STEP_SUMMARY"
      fi
      if [ -n "${GITHUB_OUTPUT:-}" ]; then
        printf 'infra_skip=true\n' >> "$GITHUB_OUTPUT"
      fi
      exit 0
    fi
    fail "test-macos cancellation is not a verified zero-step runner-less cancellation: runner_id=$runner_id, steps=$steps, status=$status"
    ;;
  *)
    fail "test-macos conclusion '$conclusion' is not eligible for an infrastructure skip"
    ;;
esac
