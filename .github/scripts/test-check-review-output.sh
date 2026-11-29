#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
check="$root/.github/scripts/check-review-output.sh"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

model='opencode/test-model'
sentinel='SENSITIVE_TEXT_SENTINEL'

good="$tmp/good.jsonl"
printf '%s\n' \
  '{"type":"step_start","timestamp":1,"part":{"type":"step-start"}}' \
  "{\"type\":\"text\",\"timestamp\":2,\"part\":{\"type\":\"text\",\"text\":\"<!-- opencode-review --> $sentinel\"}}" \
  '{"type":"tool_use","part":{"tool":"BAD<tool>&name-with-special-chars-012345678901234567890123456789"}}' \
  '{"type":"step_finish","timestamp":3,"part":{"type":"step-finish","time":{"start":1,"end":3},"tokens":{"input":10,"output":2,"reasoning":5}}}' \
  > "$good"

expect_failure() {
  local name="$1" events="$2" status="$3" needle="$4"
  local out="$tmp/$name.out" rc=0
  bash "$check" "$events" "$status" "$model" > "$out" 2>&1 || rc=$?
  if [ "$rc" -ne 1 ]; then
    printf 'FAIL: %s exited %s, expected exactly 1\n' "$name" "$rc" >&2
    exit 1
  fi
  grep -qF -- "$needle" "$out" || {
    printf 'FAIL: %s did not emit exactly: %s\n' "$name" "$needle" >&2
    exit 1
  }
  if grep -qF -- "$sentinel" "$out"; then
    printf 'FAIL: %s leaked model text in telemetry\n' "$name" >&2
    exit 1
  fi
  printf 'ok: %s exits 1 with exact error line\n' "$name"
}

bash "$check" "$good" 0 "$model" > "$tmp/good.out" 2>&1
{
  printf '%s\n' 'Review event counts: step_finish=1 step_start=1 text=1 tool_use=1'
  printf '%s\n' 'Review tool kinds: other=1'
  printf '%s\n' \
    'Review step timings ms: 2' \
    'Review token totals: input=10 output=2 reasoning=5' \
    'review output is usable for opencode/test-model'
} > "$tmp/expected.out"
diff -u "$tmp/expected.out" "$tmp/good.out" > /dev/null || {
  printf 'FAIL: good stream telemetry did not match exactly\n' >&2
  diff -u "$tmp/expected.out" "$tmp/good.out" >&2 || true
  exit 1
}
printf 'ok: good stream exits 0 with exact counts-only telemetry\n'
if grep -qF 'BAD<tool>' "$tmp/good.out"; then
  printf 'FAIL: a hostile tool name leaked into telemetry\n' >&2
  exit 1
fi
printf 'ok: hostile tool names are reported as other\n'
if grep -qF -- "$sentinel" "$tmp/good.out"; then
  printf 'FAIL: telemetry leaked model text\n' >&2
  exit 1
fi

expect_failure status "$good" 7 \
  '::error title=review_process_failed::review process failed with status 7 for opencode/test-model'

expect_failure timeout "$good" 124 \
  '::error title=review_timeout::review timed out with status 124 for opencode/test-model'

expect_failure timeout137 "$good" 137 \
  '::error title=review_timeout::review timed out with status 137 for opencode/test-model'

warn_out="$tmp/warning.out"
warn_rc=0
bash "$check" "$good" 7 "$model" warning > "$warn_out" 2>&1 || warn_rc=$?
if [ "$warn_rc" -ne 1 ]; then
  printf 'FAIL: warning mode exited %s, expected exactly 1\n' "$warn_rc" >&2
  exit 1
fi
grep -qF '::warning title=review_process_failed::review process failed with status 7 for opencode/test-model' "$warn_out" || {
  printf 'FAIL: warning mode did not emit the named warning\n' >&2
  exit 1
}
if grep -qF '::error title=' "$warn_out"; then
  printf 'FAIL: a retryable primary failure emitted an error annotation\n' >&2
  exit 1
fi
printf 'ok: a retryable primary failure is a warning and still fails closed\n'

: > "$tmp/empty.jsonl"
expect_failure empty "$tmp/empty.jsonl" 0 \
  '::error title=review_no_output::review produced no output for opencode/test-model'

printf '%s\n' \
  '{"type":"error","part":{"type":"error","name":"provider","message":"SECRET_ERROR_TEXT_LEAK"}}' \
  > "$tmp/error.jsonl"
expect_failure error "$tmp/error.jsonl" 0 \
  '::error title=review_error_event::review reported 1 error event(s) for opencode/test-model'
if grep -qF 'SECRET_ERROR_TEXT_LEAK' "$tmp/error.out"; then
  printf 'FAIL: error telemetry leaked error text\n' >&2
  exit 1
fi
printf 'ok: error telemetry prints counts only\n'

printf '%s\n' \
  '{"type":"text","part":{"type":"text","text":"no verdict here"}}' \
  > "$tmp/no-marker.jsonl"
expect_failure no-marker "$tmp/no-marker.jsonl" 0 \
  '::error title=review_no_verdict_marker::review produced no verdict marker for opencode/test-model'

printf 'ok: all five bad streams are named exactly and telemetry is text-free\n'
