#!/usr/bin/env bash
# usage: clippy-stack.sh plan | report <success|failure>   (from clippy.yml, on a pull_request event)
# plan:   sets `run` and `covered`. A PR is covered when an open PR based on its branch contains its head commit.
# report: gives every PR below this one the result, as its own required `Clippy` check.
set -euo pipefail

repo=$GITHUB_REPOSITORY owner=${GITHUB_REPOSITORY%%/*}
event() { jq -r "$1" "$GITHUB_EVENT_PATH"; }
pr=$(event .pull_request.number)
sha=$(event .pull_request.head.sha)
head=$(event .pull_request.head.ref)
base=$(event .pull_request.base.ref)
main=$(event .repository.default_branch)
fork=$(event '.pull_request.head.repo.full_name != .repository.full_name')

open_prs() { gh api -X GET "repos/$repo/pulls" -f state=open "$@"; }
contains() { [ "$(gh api "repos/$repo/compare/$1...$2" --jq .behind_by)" = 0 ]; }
# The `Clippy` checks this script made on a commit. A job's own check has no external_id of ours.
stack_checks() {
  gh api "repos/$repo/commits/$1/check-runs?check_name=Clippy&filter=all" \
    --jq '.check_runs[] | select(.external_id == "clippy-stack") | "\(.id) \(.status)"'
}
finish() { # <sha> <result> <create when missing?>
  local found id
  found=$(stack_checks "$1")
  local body=(-f status=completed -f "conclusion=$2" -f "output[title]=From #$pr, the top of the stack"
    -f "output[summary]=Clippy ran once, on #$pr, which contains this commit.")
  if [ -n "$found" ]; then
    while read -r id _; do gh api -X PATCH "repos/$repo/check-runs/$id" "${body[@]}" --silent; done <<< "$found"
  elif [ "$3" = create ]; then
    gh api "repos/$repo/check-runs" -f name=Clippy -f "head_sha=$1" -f external_id=clippy-stack "${body[@]}" --silent
  fi
}

plan() {
  if [ "$fork" = false ]; then
    # A stack is pushed one branch at a time; let the ones above this arrive.
    sleep "${SETTLE:-45}"
    while read -r above above_sha; do
      [ -n "$above" ] || continue
      if contains "$sha" "$above_sha"; then
        echo "#$above contains this commit, so clippy runs there."
        if [ -z "$(stack_checks "$sha")" ]; then
          gh api "repos/$repo/check-runs" -f name=Clippy -f "head_sha=$sha" -f external_id=clippy-stack \
            -f status=queued -f "output[title]=Waiting for #$above" \
            -f "output[summary]=Clippy runs once, on the top PR of the stack." --silent
        fi
        printf 'run=false\ncovered=true\n' >> "$GITHUB_OUTPUT"
        return
      fi
    done < <(open_prs -f "base=$head" --jq '.[] | "\(.number) \(.head.sha)"')
  fi
  # Against main, not the base: the top PR answers for the whole stack. The API lists at most 300 files.
  local files
  files=$(gh api "repos/$repo/compare/$main...$sha" --jq '.files[].filename')
  if [ "$(wc -l <<< "$files")" -lt 300 ] && ! grep -qvE '\.md$|^docs/|^\.claude/|^$' <<< "$files"; then
    echo "Only docs changed, so clippy has nothing to check."
    echo run=false >> "$GITHUB_OUTPUT"
  fi
}

report() {
  local ref=$base below below_sha below_base
  finish "$sha" "$1" keep
  [ "$fork" = false ] || return 0
  for _ in $(seq 30); do
    [ "$ref" != "$main" ] || break
    read -r below below_sha below_base < <(open_prs -f "head=$owner:$ref" \
      --jq '.[0] // empty | "\(.number) \(.head.sha) \(.base.ref)"') || break
    if contains "$below_sha" "$sha"; then
      echo "#$below: $1"
      finish "$below_sha" "$1" create
    else
      echo "#$below has commits this PR lacks, so it runs clippy itself."
    fi
    ref=$below_base
  done
}

"$@"
