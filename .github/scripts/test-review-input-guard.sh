#!/usr/bin/env bash
set -euo pipefail

# Offline fixture for guard-review-inputs.sh. The gh stub records every call
# instead of reaching the network, so the fork case can prove that neither a
# secret nor a comment is used. The workflow half reads the shipped check.yml
# to prove the guard gate sits on every step that runs under always().
root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
guard="$root/.github/scripts/guard-review-inputs.sh"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

cat > "$tmp/gh" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$GH_CALLS"
exit 0
STUB
chmod 755 "$tmp/gh"

all_green='{"fmt":{"result":"success"},"clippy":{"result":"success"},"test":{"result":"success"},"msrv":{"result":"success"},"deny":{"result":"success"},"docs":{"result":"success"},"mutants":{"result":"success"}}'
fmt_red='{"fmt":{"result":"failure"},"clippy":{"result":"success"},"test":{"result":"success"},"msrv":{"result":"success"},"deny":{"result":"success"},"docs":{"result":"success"},"mutants":{"result":"success"}}'

# GITHUB_OUTPUT and captured stdout share $tmp/out: the guard appends the
# allowed= line to the former and the ::error:: annotation to the latter.
invoke() {
  local head_repo="$1" needs="$2"
  : > "$tmp/out"
  rm -f -- "$tmp/gh.calls"
  GH_CALLS="$tmp/gh.calls" \
    REPO=owner/repo PR=7 HEAD_SHA=deadbeef \
    NEEDS="$needs" HEAD_REPO="$head_repo" \
    GITHUB_OUTPUT="$tmp/out" GH="$tmp/gh" \
    bash "$guard" >> "$tmp/out" 2>&1
}

# HEAD_REPO may be absent from the event payload entirely; the guard must
# treat an unset value the same as a foreign repo and fail closed.
invoke_unset() {
  local needs="$1"
  : > "$tmp/out"
  rm -f -- "$tmp/gh.calls"
  GH_CALLS="$tmp/gh.calls" \
    REPO=owner/repo PR=7 HEAD_SHA=deadbeef \
    NEEDS="$needs" \
    GITHUB_OUTPUT="$tmp/out" GH="$tmp/gh" \
    bash "$guard" >> "$tmp/out" 2>&1
}

has_line() {
  grep -Fxq -- "$2" "$1"
}

# 1. A head from a different repo is blocked by name before any gh call.
rc=0
invoke someone/barn "$all_green" || rc=$?
if [ "$rc" -ne 1 ]; then
  printf 'FAIL: fork case exited %s, expected exactly 1\n' "$rc" >&2
  exit 1
fi
if ! has_line "$tmp/out" \
  '::error::review blocked: pull request from a fork; no secrets for the reviewer'; then
  printf 'FAIL: fork case did not emit the exact fork error line\n' >&2
  exit 1
fi
if ! has_line "$tmp/out" 'allowed=false'; then
  printf 'FAIL: fork case did not write allowed=false\n' >&2
  exit 1
fi
if [ -s "$tmp/gh.calls" ]; then
  printf 'FAIL: fork case called gh; no secret or comment may be used\n' >&2
  exit 1
fi
printf 'ok: fork blocked by name with no gh call\n'

# 2. Same repo and every need green: allow the reviewer, touch nothing else.
rc=0
invoke owner/repo "$all_green" || rc=$?
if [ "$rc" -ne 0 ]; then
  printf 'FAIL: green case exited %s, expected exactly 0\n' "$rc" >&2
  exit 1
fi
if grep -q '::error::' "$tmp/out"; then
  printf 'FAIL: green case emitted an error annotation\n' >&2
  exit 1
fi
if ! has_line "$tmp/out" 'allowed=true'; then
  printf 'FAIL: green case did not write allowed=true\n' >&2
  exit 1
fi
if [ -s "$tmp/gh.calls" ]; then
  printf 'FAIL: green case called gh\n' >&2
  exit 1
fi
printf 'ok: same-repo green exits 0\n'

# 3. A red need is named even though the gh stub returns no check-run legs.
rc=0
invoke owner/repo "$fmt_red" || rc=$?
if [ "$rc" -ne 1 ]; then
  printf 'FAIL: red-dependency case exited %s, expected exactly 1\n' "$rc" >&2
  exit 1
fi
if ! has_line "$tmp/out" '::error::review blocked: dependency fmt is red'; then
  printf 'FAIL: red dependency was not named exactly as dependency fmt is red\n' >&2
  exit 1
fi
if ! grep -qF 'pr comment' "$tmp/gh.calls"; then
  printf 'FAIL: red dependency did not post a gh pr comment\n' >&2
  exit 1
fi
printf 'ok: red dependency named and commented\n'

# 4. An absent HEAD_REPO is fork-equivalent: blocked by name, no gh call.
rc=0
invoke_unset "$all_green" || rc=$?
if [ "$rc" -ne 1 ]; then
  printf 'FAIL: unset HEAD_REPO case exited %s, expected exactly 1\n' "$rc" >&2
  exit 1
fi
if ! has_line "$tmp/out" \
  '::error::review blocked: pull request from a fork; no secrets for the reviewer'; then
  printf 'FAIL: unset HEAD_REPO case did not emit the exact fork error line\n' >&2
  exit 1
fi
if ! has_line "$tmp/out" 'allowed=false'; then
  printf 'FAIL: unset HEAD_REPO case did not write allowed=false\n' >&2
  exit 1
fi
if [ -s "$tmp/gh.calls" ]; then
  printf 'FAIL: unset HEAD_REPO case called gh; no secret or comment may be used\n' >&2
  exit 1
fi
printf 'ok: an unset HEAD_REPO is blocked by name with no gh call\n'

# 5. A fork with a red need is still blocked by name first: the dependency
# is never reported, so the output must not contain that word at all.
rc=0
invoke someone/barn "$fmt_red" || rc=$?
if [ "$rc" -ne 1 ]; then
  printf 'FAIL: fork-with-red-needs case exited %s, expected exactly 1\n' "$rc" >&2
  exit 1
fi
if ! has_line "$tmp/out" \
  '::error::review blocked: pull request from a fork; no secrets for the reviewer'; then
  printf 'FAIL: fork-with-red-needs case did not emit the exact fork error line\n' >&2
  exit 1
fi
if ! has_line "$tmp/out" 'allowed=false'; then
  printf 'FAIL: fork-with-red-needs case did not write allowed=false\n' >&2
  exit 1
fi
if [ -s "$tmp/gh.calls" ]; then
  printf 'FAIL: fork-with-red-needs case called gh; no secret or comment may be used\n' >&2
  exit 1
fi
if grep -qF 'dependency' "$tmp/out"; then
  printf 'FAIL: fork-with-red-needs case reported a dependency before blocking\n' >&2
  exit 1
fi
printf 'ok: a fork with red needs is blocked by name before needs are reported\n'

# The review job lives in exactly one workflow; discover it rather than
# naming a file. A missing or duplicated review job fails closed.
workflows=()
for candidate in "$root"/.github/workflows/*.yml; do
  [ -f "$candidate" ] || continue
  if grep -qE '^  review:' "$candidate"; then
    workflows+=("$candidate")
  fi
done
if [ "${#workflows[@]}" -ne 1 ]; then
  printf 'FAIL: expected exactly one workflow with a review job, found %s\n' \
    "${#workflows[@]}" >&2
  exit 1
fi
workflow="${workflows[0]}"

block="$tmp/review-block.yml"
awk '
  /^  review:/ { in_review = 1; print; next }
  in_review && /^  [a-z]/ { exit }
  in_review { print }
' "$workflow" > "$block"
if [ ! -s "$block" ]; then
  printf 'FAIL: could not extract the review job block\n' >&2
  exit 1
fi

gate="steps.guard.outputs.allowed == 'true'"

# Forks must reach the job so the guard can name the block; the job-level if:
# may no longer exclude them on head.repo.full_name.
# The job-level if: may be folded over several lines; read the whole block.
job_if=$(awk '
  /^    if:/ { in_if = 1; print; next }
  in_if && /^    [a-z]/ { exit }
  in_if { print }
' "$block")
if [ -z "$job_if" ]; then
  printf 'FAIL: review job has no if: line\n' >&2
  exit 1
fi
if ! printf '%s\n' "$job_if" | grep -qF 'always() &&'; then
  printf 'FAIL: review job if: lost always() &&\n' >&2
  exit 1
fi
if printf '%s\n' "$job_if" | grep -qF 'head.repo.full_name'; then
  printf 'FAIL: review job if: still excludes forks by head.repo.full_name\n' >&2
  exit 1
fi

# The guard runs on pinned scripts: the base-commit pin must precede it.
if ! awk '
  index($0, "- name: Pin review scripts to the base commit") { pinned = 1 }
  index($0, "- name: Require successful dependencies") && !pinned {
    early = 1; exit
  }
  END { exit early }
' "$block"; then
  printf 'FAIL: guard step appears before the trusted-script pin\n' >&2
  exit 1
fi
printf 'ok: trusted scripts pinned before guard\n'

# Mirror that ordering on the head-reading steps: a fork or red dependency
# must be named before the job reads check-runs or PR metadata with gh.
guard_line=$(grep -nF -- '- name: Require successful dependencies' "$block" | cut -d: -f1 | head -n 1 || true)
core_line=$(grep -nF -- '- name: Check core gates' "$block" | cut -d: -f1 | head -n 1 || true)
fetch_line=$(grep -nF -- '- name: Fetch PR metadata' "$block" | cut -d: -f1 | head -n 1 || true)
if [ -z "$guard_line" ] || [ -z "$fetch_line" ] \
  || [ "$guard_line" -ge "$fetch_line" ]; then
  printf 'FAIL: Fetch PR metadata appears before the guard\n' >&2
  exit 1
fi
if [ -n "$core_line" ] && [ "$core_line" -le "$guard_line" ]; then
  printf 'FAIL: Check core gates appears before the guard\n' >&2
  exit 1
fi
printf 'ok: guard runs before core gates (when present) and Fetch PR metadata\n'

guard_id=$(awk '
  index($0, "- name: Require successful dependencies") { in_guard = 1; next }
  in_guard && /^      - / { exit }
  in_guard && /^        id: guard$/ { found = 1 }
  END { print found ? "guard" : "" }
' "$block")
if [ "$guard_id" != guard ]; then
  printf 'FAIL: guard step is missing id: guard\n' >&2
  exit 1
fi
printf 'ok: guard step has id: guard\n'

# The guard itself must come from the base, never from the PR under review.
if ! grep -qF '            .github/scripts/guard-review-inputs.sh \' "$block"; then
  printf 'FAIL: guard script is not in the base-script pin allowlist\n' >&2
  exit 1
fi
printf 'ok: guard script restored from base allowlist\n'

gate_count=$({ grep -oF -- "$gate" "$block" || true; } | wc -l | tr -d '[:space:]')
if [ "$gate_count" -lt 4 ]; then
  printf 'FAIL: expected at least 4 guard gates in review job, found %s\n' \
    "$gate_count" >&2
  exit 1
fi

# Every failure-tolerant step needs the gate on its own if: block,
# whether that if: is a single line or a folded (if: >-) scalar.
bad_steps=$(awk -v needle="$gate" '
  function flush() {
    if (name == "") return
    tolerant = index(if_text, "always()") || index(if_text, "!cancelled()") || index(if_text, "success() || failure()") || index(if_text, "failure()")
    if (tolerant && !index(if_text, needle)) print name
    name = ""
  }
  /^      - / {
    flush()
    name = $0
    sub(/^      - /, "", name)
    if_text = ""
    in_if = 0
    next
  }
  in_if && /^          / { if_text = if_text "\n" $0; next }
  /^        if:/ { in_if = 1; if_text = $0; next }
  in_if { in_if = 0 }
  END { flush() }
' "$block")
if [ -n "$bad_steps" ]; then
  while IFS= read -r name; do
    printf 'FAIL: step %s runs under always() without the guard gate\n' \
      "$name" >&2
  done <<< "$bad_steps"
  exit 1
fi

if ! grep -qF "emit review_no_verdict_marker 'review produced no verdict marker for %s'" \
  "$root/.github/scripts/check-review-output.sh"; then
  printf 'FAIL: barn no-verdict error string changed\n' >&2
  exit 1
fi
printf 'ok: barn no-verdict error string intact\n'

secret_count=$({ grep -oF 'secrets.OPENCODE_CLIENT_ID' "$block" || true; } \
  | wc -l | tr -d '[:space:]')
if [ "$secret_count" -ne 1 ]; then
  printf 'FAIL: expected exactly one secrets.OPENCODE_CLIENT_ID in review job, found %s\n' \
    "$secret_count" >&2
  exit 1
fi
printf 'ok: workflow gates every always() step\n'
