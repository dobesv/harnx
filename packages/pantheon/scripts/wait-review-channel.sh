#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Sourced only by wait-for-pr-stable.sh when a review channel is configured.

review_client=(python3 "$script_dir/harnx-review-client.py")
review_errors=0
review_repo_id=""
review_url=""
review_sha="$expected_sha"
review_healthy=1
pr_state=UNKNOWN
head_oid=""

review_failure() {
  if [[ "$1" == *'"error":"review_output_too_large"'* ]]; then
    local error_url
    error_url=$(printf '%s' "$1" | python3 -c 'import json,sys; print(json.load(sys.stdin)["url"])')
    say "REVIEW_OUTPUT_TOO_LARGE
reason=review_output_too_large
source=harnx-review
url=${error_url}
details=$1"
    exit 1
  fi
  review_errors=$((review_errors + 1))
  # Client diagnostics are fixed/redacted, never raw upstream errors or headers.
  printf 'Review channel failed (attempt %s/3): %.240s\n' "$review_errors" "$1" >&2
  emit_title "Review channel failed, retry ${review_errors}/3"
  review_healthy=0
  if ((review_errors >= 3)); then
    say "REVIEW_CHANNEL_UNAVAILABLE
reason=review_channel_unavailable
source=harnx-review
repo=${repo}
head_sha=${review_sha}
url=${review_url}
last_github_state=${pr_state}
last_github_head=${head_oid}"
    exit 1
  fi
}

review_github_target() {
  local attempt target_output
  for attempt in 1 2 3; do
    if target_output=$(gh "$@" 2>"$stderr_file"); then
      printf '%s\n' "$target_output"
      return 0
    fi
    printf 'Could not infer pushed review target through GitHub (attempt %s/3).\n' "$attempt" >&2
    ((attempt == 3)) || sleep_until_next_poll
  done
  return 1
}

prepare_review_target() {
  if [[ -n "$pr_url" ]]; then
    local target expected_repo_id="$review_repo_id"
    # REST exposes both immutable base identity and fork identity, even for PR_URL-only calls.
    local path="${pr_url#https://}"
    path="${path#*/}"
    path="${path%/}"
    local pr_repo="${path%/pull/*}" number="${path##*/}"
    if ! target=$(review_github_target api "repos/${pr_repo}/pulls/${number}" \
      --jq '[.base.repo.full_name, (.base.repo.id | tostring), .head.repo.full_name, .head.ref, .head.sha, .base.ref] | @tsv'); then
      printf 'Could not infer review target from pull request.\n' >&2
      exit 1
    fi
    local head_repo inferred_sha
    # macOS bash 3.2 backs here-strings with temp files outside TMPDIR, which the
    # review sandbox denies. Process substitution uses /dev/fd instead.
    IFS=$'\t' read -r repo review_repo_id head_repo branch inferred_sha base < <(printf '%s\n' "$target")
    if [[ -z "$repo" || -z "$head_repo" || -z "$branch" || ! "$inferred_sha" =~ ^[0-9a-fA-F]{40}$ || ! "$review_repo_id" =~ ^[0-9]+$ ]]; then
      printf 'GitHub returned incomplete review target identity.\n' >&2
      exit 1
    fi
    if [[ -n "$expected_repo_id" && "$expected_repo_id" != "$review_repo_id" ]]; then
      say 'REVIEW_CHANNEL_UNSUPPORTED
reason=review_channel_repository_changed'
      exit 1
    fi
    if [[ "$(printf %s "$head_repo" | tr "[:upper:]" "[:lower:]")" != "$(printf %s "$repo" | tr "[:upper:]" "[:lower:]")" ]]; then
      say 'REVIEW_CHANNEL_UNSUPPORTED
reason=review_channel_cross_repo_unsupported'
      exit 1
    fi
    review_sha="${review_sha:-$inferred_sha}"
  else
    if [[ -n "$head_owner" && "$(printf %s "$head_owner" | tr "[:upper:]" "[:lower:]")" != "$(printf %s "${repo%%/*}" | tr "[:upper:]" "[:lower:]")" ]]; then
      say 'REVIEW_CHANNEL_UNSUPPORTED
reason=review_channel_cross_repo_unsupported'
      exit 1
    fi
    if [[ -z "$review_sha" ]]; then
      local encoded_branch
      encoded_branch=$(python3 -c 'import sys,urllib.parse; print(urllib.parse.quote(sys.argv[1],safe=""))' "$branch")
      if ! review_sha=$(review_github_target api "repos/${repo}/commits/${encoded_branch}" --jq '.sha'); then
        printf 'Could not resolve pushed branch SHA through GitHub.\n' >&2
        exit 1
      fi
    fi
  fi
  if [[ ! "$review_sha" =~ ^[0-9a-fA-F]{40}$ ]]; then
    printf 'Expected pushed SHA must be a full 40-digit commit id.\n' >&2
    exit 1
  fi
  review_sha=$(printf %s "$review_sha" | tr "[:upper:]" "[:lower:]")
  say "Review target pinned: ${repo}@${review_sha}"
}

poll_review_channel() {
  review_healthy=1
  local response fields
  if [[ -z "$review_url" ]]; then
    local args=(url --repo "$repo" --head "$review_sha" --head-label "$branch")
    [[ -z "$base" ]] || args+=(--base "$base")
    [[ -z "$review_repo_id" ]] || args+=(--repo-id "$review_repo_id")
    if ! response=$("${review_client[@]}" "${args[@]}"); then
      review_failure "$response"
      return
    fi
    fields=$(printf '%s' "$response" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["repo"]["id"],d["repo"]["name"]["owner"]+"/"+d["repo"]["name"]["name"],d["head_sha"],d["url"],sep="\t")')
    IFS=$'\t' read -r review_repo_id repo review_sha review_url < <(printf '%s\n' "$fields")
    emit_progress "Waiting for submitted review · ${review_sha:0:12}" "[Review pushed commit](${review_url})"
  fi
  if ! response=$("${review_client[@]}" comments --repo-id "$review_repo_id" --head-sha "$review_sha" --review-url "$review_url"); then
    review_failure "$response"
    return
  fi
  review_errors=0
  if printf '%s' "$response" | python3 -c 'import json,sys; sys.exit(0 if json.load(sys.stdin)["ready"] else 1)'; then
    # One compact JSON line, <=64KiB, kept out of JSONL progress. No cursor is advanced.
    say "REVIEW_SUBMITTED
reason=review_submitted
source=harnx-review
repo=${repo}
head_sha=${review_sha}
url=${review_url}
review=${response}"
    exit 0
  fi
}

prepare_review_target
