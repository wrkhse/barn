#!/usr/bin/env bash
set -euo pipefail

# Five distinct no-result failures, each named, so a review that produces no
# usable verdict is diagnosable from the job log alone. Telemetry is counts,
# kinds and timings only: never the prompt, event text or token contents.
events=${1:?usage: check-review-output.sh EVENTS STATUS MODEL}
status=${2:?usage: check-review-output.sh EVENTS STATUS MODEL}
model=${3:?usage: check-review-output.sh EVENTS STATUS MODEL}

level=${4:-error}
case "$level" in
  error|warning) ;;
  *) printf 'FAIL: level must be error or warning\n' >&2; exit 2 ;;
esac

emit() {
  local title="$1" message
  shift
  printf -v message "$@"
  printf '::%s title=%s::%s\n' "$level" "$title" "$message" >&2
}

telemetry() {
  [ -s "$events" ] || return 0
  jq -e . "$events" > /dev/null 2>&1 || return 0
  printf 'Review event counts: %s\n' \
    "$(jq -sr 'group_by(.type) | map("\(.[0].type)=\(length)") | join(" ")' "$events")"
  printf 'Review tool kinds: %s\n' \
    "$(jq -sr '[.[] | select(.type == "tool_use") | .part.tool] | map(select(. != null)) | map(if (type == "string" and length <= 40 and test("^[A-Za-z0-9_.-]+$")) then . else "other" end) | group_by(.) | map("\(.[0])=\(length)") | join(" ")' "$events")"
  printf 'Review step timings ms: %s\n' \
    "$(jq -sr '[.[] | select(.type == "step_finish") | ((.part.time.end // 0) - (.part.time.start // 0))] | add // 0' "$events")"
  printf 'Review token totals: %s\n' \
    "$(jq -sr '[.[] | select(.type == "step_finish") | .part.tokens] | {i:(map(.input // 0)|add), o:(map(.output // 0)|add), r:(map(.reasoning // 0)|add)} | "input=\(.i) output=\(.o) reasoning=\(.r)"' "$events")"
}

if [ "$status" -eq 124 ] || [ "$status" -eq 137 ]; then
  telemetry
  emit review_timeout 'review timed out with status %s for %s' "$status" "$model"
  exit 1
fi

if [ "$status" -ne 0 ]; then
  telemetry
  emit review_process_failed 'review process failed with status %s for %s' "$status" "$model"
  exit 1
fi

if [ ! -s "$events" ] || ! jq -e . "$events" > /dev/null 2>&1; then
  emit review_no_output 'review produced no output for %s' "$model"
  exit 1
fi

error_count=$(jq -sr '[.[] | select(.type == "error")] | length' "$events")
if [ "$error_count" -ne 0 ]; then
  telemetry
  emit review_error_event 'review reported %s error event(s) for %s' "$error_count" "$model"
  exit 1
fi

# Deliberately looser than post-review.sh's line-1 marker rule: a reply whose
# marker is misplaced still reaches post-review's single repair turn, and that
# strict gate rejects it (see test-review-post.sh).
if ! jq -es 'any(.[]; .type == "text" and ((.part.text // "") | contains("<!-- opencode-review -->")))' "$events" > /dev/null; then
  telemetry
  emit review_no_verdict_marker 'review produced no verdict marker for %s' "$model"
  exit 1
fi

telemetry
printf 'review output is usable for %s\n' "$model"
