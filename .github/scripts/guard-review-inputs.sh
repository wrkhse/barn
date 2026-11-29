#!/usr/bin/env bash
set -euo pipefail

: "${REPO:?REPO is required}"
: "${PR:?PR is required}"
: "${HEAD_SHA:?HEAD_SHA is required}"
: "${NEEDS:?NEEDS is required}"

GH="${GH:-gh}"
head_repo="${HEAD_REPO:-}"

allow() {
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    printf 'allowed=%s\n' "$1" >> "$GITHUB_OUTPUT"
  fi
}

block() {
  printf '::error::%s\n' "$1"
  allow false
  exit 1
}

# HEAD_REPO is an input: check.yml supplies github.event.pull_request.head.repo.full_name.
if [[ "$head_repo" != "$REPO" ]]; then
  block "review blocked: pull request from a fork; no secrets for the reviewer"
fi

word() {
  case "$1" in
    failure) printf 'red' ;;
    "") printf 'unknown' ;;
    *) printf '%s' "$1" ;;
  esac
}

if ! blocked_rows=$(printf '%s\n' "$NEEDS" \
  | jq -r 'to_entries[]
           | select(.value.result != "success")
           | [.key, (.value.result // "")] | @tsv'); then
  blocked=("dependency needs-results is unknown")
else
  blocked=()
  while IFS=$'\t' read -r name result; do
    if [[ -n "$name" ]]; then
      blocked+=("dependency $name is $(word "$result")")
    fi
  done <<< "$blocked_rows"
fi

if (( ${#blocked[@]} > 0 )); then
  if runs=$("$GH" api --paginate "repos/$REPO/commits/$HEAD_SHA/check-runs?per_page=100"); then
    legs=$(printf '%s\n' "$runs" | jq -s -r '
      [.[].check_runs[]]
      | map(select(.name | startswith("package (") or startswith("pre-commit (")))
      | sort_by(.completed_at // "") | group_by(.name) | map(.[-1])
      | map(select(.conclusion != "success")
            | "dependency \(.name) is \(if .conclusion == "failure" then "red" else .conclusion end)")
      | join(", ")') || legs=""
    if [[ -n "$legs" ]]; then
      blocked+=("$legs")
    fi
  fi
  message=$(IFS=', '; printf '%s' "${blocked[*]}")
  printf '::error::review blocked: %s\n' "$message"
  allow false
  "$GH" pr comment "$PR" -R "$REPO" --body "review blocked: $message. The required review context is failed by name; no model call was made. Re-run the Check workflow after the dependency is green."
  exit 1
fi

allow true
