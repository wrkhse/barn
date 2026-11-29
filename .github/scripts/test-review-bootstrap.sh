#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
workflow="$root/.github/workflows/check.yml"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

# Read the shipped bootstrap loop out of the workflow, not a copy of it.
awk '
  /^      - name: Pin review scripts to the base commit$/ { in_step = 1; next }
  in_step && /^      - name:/ { exit }
  in_step && /^        run: \|[[:space:]]*$/ { in_run = 1; next }
  in_run && /^  [^[:space:]#]/ { exit }
  in_run { sub(/^          /, ""); print }
' "$workflow" > "$tmp/bootstrap.sh"

if ! grep -qF 'refusing HEAD fallback' "$tmp/bootstrap.sh"; then
  printf 'FAIL: could not read the pinned-script bootstrap run block\n' >&2
  exit 1
fi
if ! grep -qF 'rm -rf -- .github/scripts' "$tmp/bootstrap.sh"; then
  printf 'FAIL: bootstrap does not remove the PR scripts tree\n' >&2
  exit 1
fi

make_repo() {
  local dir="$1" with_new="$2"
  mkdir -p "$dir"
  git -C "$dir" init -q
  git -C "$dir" config user.email tester
  git -C "$dir" config user.name tester
  mkdir -p "$dir/.github/scripts"
  printf 'base\n' > "$dir/.github/scripts/review-prompt.txt"
  printf 'base\n' > "$dir/.github/scripts/enforce-review-verdict.sh"
  printf 'base\n' > "$dir/.github/scripts/enforce-review-verdict.jq"
  printf 'base\n' > "$dir/.github/scripts/test-enforce-verdict.sh"
  git -C "$dir" add -A
  git -C "$dir" commit -qm base
  base_commit=$(git -C "$dir" rev-parse HEAD)
  if [ "$with_new" = yes ]; then
    printf 'head copy from PR\n' > "$dir/.github/scripts/check-review-output.sh"
    printf 'unlisted pr script\n' > "$dir/.github/scripts/unlisted.sh"
    printf 'PR-MODIFIED\n' > "$dir/.github/scripts/review-prompt.txt"
    git -C "$dir" add -A
    git -C "$dir" commit -qm head
  fi
  printf '%s\n' "$base_commit"
}

base=$(make_repo "$tmp/added" yes)
(cd "$tmp/added" && BASE_SHA="$base" bash "$tmp/bootstrap.sh") \
  > "$tmp/added.out" 2>&1 || {
  cat -- "$tmp/added.out" >&2
  printf 'FAIL: bootstrap failed on the added fixture\n' >&2
  exit 1
}
grep -qF 'head copy from PR' "$tmp/added/.github/scripts/check-review-output.sh" || {
  printf 'FAIL: allowlisted A file was not restored from HEAD\n' >&2
  exit 1
}
[ ! -e "$tmp/added/.github/scripts/unlisted.sh" ] || {
  printf 'FAIL: an unlisted PR-added script survived\n' >&2
  exit 1
}
[ "$(cat -- "$tmp/added/.github/scripts/review-prompt.txt")" = base ] || {
  printf 'FAIL: a PR-modified base script did not revert to base contents\n' >&2
  exit 1
}
printf 'ok: exact base tree, allowlisted restore, no unlisted PR scripts\n'

base=$(make_repo "$tmp/absent" no)
if (cd "$tmp/absent" && BASE_SHA="$base" bash "$tmp/bootstrap.sh") \
  > "$tmp/absent.out" 2>&1; then
  printf 'FAIL: an allowlisted base-absent non-A file was accepted\n' >&2
  exit 1
fi
grep -qF 'not added by this PR; refusing HEAD fallback' "$tmp/absent.out" || {
  printf 'FAIL: missing named bootstrap error\n' >&2
  exit 1
}
printf 'ok: an allowlisted base-absent non-A file fails closed\n'

printf 'ok: review bootstrap fixtures pass\n'
