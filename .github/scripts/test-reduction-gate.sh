#!/usr/bin/env bash
set -euo pipefail

# Named offline fixture for the reduced required-set: the PR keeps only the
# essential gates and review-fixtures, nightly keeps msrv/docs and the full
# mutant fan-out, and the review verdict and its input guard still name only
# the essential gates. No network, no installs, no processes outside $tmp.
root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
check="$root/.github/workflows/check.yml"
nightly="$root/.github/workflows/nightly.yml"
program="$root/.github/scripts/enforce-review-verdict.jq"
guard="$root/.github/scripts/guard-review-inputs.sh"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

die() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

[ -f "$check" ]   || die 'check.yml is missing'
[ -f "$nightly" ] || die 'nightly.yml is missing'
[ -f "$program" ] || die 'enforce-review-verdict.jq is missing'
[ -f "$guard" ]   || die 'guard-review-inputs.sh is missing'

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
printf '%s\n' clippy deny fmt linux-nonddebian mutants review \
  review-fixtures-macos test test-macos test-macos-infra-skip \
  | LC_ALL=C sort > "$tmp/jobs.expected"
if ! diff -u "$tmp/jobs.expected" "$tmp/jobs.actual" > "$tmp/jobs.diff"; then
  cat "$tmp/jobs.diff" >&2
  die 'PR job set is not the reduced set'
fi
for absent in msrv docs mutants-shard; do
  if has_line "$tmp/jobs.actual" "$absent"; then
    die "PR job set still contains $absent"
  fi
done
# All seven required contexts still appear as job keys or a job block name,
# and the new classification job is deliberately not one of them.
for name in review fmt clippy test mutants deny; do
  has_line "$tmp/jobs.actual" "$name" || die "required context $name is no longer a job key"
done
grep -Fq -- 'name: review-fixtures (macos-latest)' "$check" \
  || die 'required context review-fixtures (macos-latest) is missing'
classify_block=$(job_block test-macos-infra-skip "$check")
[ -n "$classify_block" ] || die 'classification job is missing'
grep -Fq -- 'name: test-macos infrastructure classification (non-required)' <<< "$classify_block" \
  || die 'classification job is not marked non-required'
review_block=$(job_block review "$check")
if grep -Fq -- 'test-macos-infra-skip' <<< "$review_block"; then
  die 'classification job leaked into the required review needs'
fi
printf '%s\n' 'ok: seven required contexts remain; classification is not one of them'
rf=$(job_block review-fixtures-macos "$check")
[ -n "$rf" ] || die 'review-fixtures-macos job is missing'
grep -Fq -- 'name: review-fixtures (macos-latest)' <<< "$rf" \
  || die 'review-fixtures-macos does not carry the required context name'
printf '%s\n' \
  'ok: PR required contexts are review, review-fixtures (macos-latest), fmt, clippy, test, mutants, deny'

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

# 3. Review still needs the essential gates and enforces the posted verdict.
review=$(job_block review "$check")
[ -n "$review" ] || die 'review job is missing'
needs=$(awk '
  /^    needs:/ { in_needs = 1; print; next }
  in_needs && /^    [a-z]/ { exit }
  in_needs { print }
' <<< "$review")
[ -n "$needs" ] || die 'review job has no needs: line'
for key in fmt clippy test deny mutants; do
  grep -Fq -- "$key" <<< "$needs" || die "review needs lost $key"
done
for absent in msrv docs; do
  if grep -Fq -- "$absent" <<< "$needs"; then
    die "review needs still contain $absent"
  fi
done
grep -Fq -- '- name: Enforce posted review verdict' <<< "$review" \
  || die 'review lost the Enforce posted review verdict step'
grep -Fq -- '.github/scripts/enforce-review-verdict.sh' <<< "$review" \
  || die 'the verdict step no longer invokes enforce-review-verdict.sh'
printf '%s\n' \
  'ok: review still needs every essential gate and enforces the posted verdict'

# 4. The shipped verdict program, driven by synthetic gh-shaped comments.
marker='<!-- opencode-review -->'
author=41898282
head=0123456789abcdef0123456789abcdef01234567
other_head=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa

comment() {
  jq -nc --argjson id "$1" --argjson author "$2" --arg body "$3" \
    '{id:$id, user:{id:$author}, body:$body}'
}

# The meta sits at split("\n")[3], as the shipped program expects.
marker_body() {
  local verdict="$1" sha="${2:-$head}" meta
  meta=$(jq -nc --arg head "$sha" --arg verdict "$verdict" \
    '{head:$head, base:"base", verdict:$verdict, body:"body"}')
  printf '%s\n%s\nreviewer\n<!-- opencode-review-meta %s -->\n' \
    "$marker" "$verdict" "$meta"
}

run_jq() {
  set +e
  jq -rs --arg marker "$marker" --argjson author "$author" --arg head "$head" \
    "$(cat "$program")" <<< "$1" > "$tmp/jq.out" 2> "$tmp/jq.err"
  JQ_RC=$?
  set -e
}

run_jq "$(comment 200 "$author" 'Just a comment.')"
[ "$JQ_RC" -ne 0 ] || die 'an unbound verdict passed with no marker comment'
printf '%s\n' \
  'ok: unbound review verdict with no marker blocks under the reduced set'

run_jq "$(comment 200 "$author" "$(marker_body '**Verdict: FIX FIRST**')")"
[ "$JQ_RC" -ne 0 ] || die 'a FIX FIRST verdict passed under the reduced set'
printf '%s\n' 'ok: a FIX FIRST verdict blocks under the reduced set'

run_jq "$(comment 200 "$author" "$(marker_body '**Verdict: MERGE AS IS**' "$other_head")")"
[ "$JQ_RC" -ne 0 ] || die 'a verdict bound to another head passed'
printf '%s\n' 'ok: a verdict bound to another head blocks under the reduced set'

run_jq "$(comment 200 "$author" "$(marker_body '**Verdict: MERGE AS IS**')")"
if [ "$JQ_RC" -ne 0 ]; then
  cat "$tmp/jq.err" >&2
  die 'a MERGE AS IS verdict bound to this head was blocked'
fi
printf '%s\n' 'Posted verdict **Verdict: MERGE AS IS** allows the merge.' \
  > "$tmp/jq.expected"
if ! diff -u "$tmp/jq.expected" "$tmp/jq.out" > "$tmp/jq.diff"; then
  cat "$tmp/jq.diff" >&2
  die 'the passing verdict did not emit the exact allow line'
fi
printf '%s\n' 'ok: a MERGE AS IS verdict bound to this head passes'

# 5. The shipped input guard, driven by a gh stub and the reduced NEEDS set.
cat > "$tmp/gh" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$GH_CALLS"
exit 0
STUB
chmod 755 "$tmp/gh"

needs_json() {
  jq -nc --arg red "${1:-}" '
    ["fmt", "clippy", "test", "deny", "mutants"]
    | map({key: ., value: {result: (if . == $red then "failure" else "success" end)}})
    | from_entries'
}

invoke_guard() {
  : > "$tmp/guard.out"
  : > "$tmp/guard.env"
  : > "$tmp/gh.calls"
  set +e
  REPO=owner/repo PR=7 HEAD_SHA=deadbeef HEAD_REPO=owner/repo \
    GITHUB_OUTPUT="$tmp/guard.env" GH="$tmp/gh" GH_CALLS="$tmp/gh.calls" \
    NEEDS="$(needs_json "${1:-}")" \
    bash "$guard" >> "$tmp/guard.out" 2>&1
  GUARD_RC=$?
  set -e
}

block_case() {
  local name="$1" ok_line="$2"
  invoke_guard "$name"
  [ "$GUARD_RC" -eq 1 ] || die "red $name exited $GUARD_RC, expected exactly 1"
  has_line "$tmp/guard.out" "::error::review blocked: dependency $name is red" \
    || die "red $name did not emit the exact block line"
  printf '%s\n' "$ok_line"
}

block_case fmt 'ok: red fmt blocks the reduced gate'
block_case test 'ok: red test blocks the reduced gate'
block_case mutants 'ok: red mutants blocks the reduced gate'

invoke_guard ''
[ "$GUARD_RC" -eq 0 ] || die "all-green reduced set exited $GUARD_RC, expected exactly 0"
has_line "$tmp/guard.env" 'allowed=true' \
  || die 'all-green reduced set did not write allowed=true'
printf '%s\n' 'ok: all-green reduced set exits 0 with allowed=true'

printf '%s\n' 'ok: reduced required-set gate fixtures pass'
