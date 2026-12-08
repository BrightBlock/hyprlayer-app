# shellcheck shell=bash
# publish.sh's GitHub releases, sourced by a script that defines ok, send, sha256, DRY_RUN and RELEASES_REPO.

# gh_release <tag> <notes file> <create flags…> -- <asset…>: creates the release. One that exists gets this
# notes body, and the assets it lacks or holds with other bytes. Matching assets stay, so an updater never
# meets a half-replaced release.
gh_release() {
  local tag=$1 notes=$2 flags=() assets=() body live file
  shift 2
  while [[ $1 != -- ]]; do flags+=("$1"); shift; done
  shift
  if ((DRY_RUN)) || ! gh release view "$tag" --repo "$RELEASES_REPO" >/dev/null 2>&1; then
    send gh release create "$tag" --repo "$RELEASES_REPO" --verify-tag --notes-file "$notes" "${flags[@]}" "$@"
    return
  fi
  body="$(gh release view "$tag" --repo "$RELEASES_REPO" --json body --jq .body)"
  # GitHub hands back CRLF for a body saved on the web.
  if [[ ${body//$'\r'/} != "$(cat "$notes")" ]]; then
    gh release edit "$tag" --repo "$RELEASES_REPO" --notes-file "$notes" >/dev/null
    ok "Updated $tag's release notes"
  fi
  live="$(gh api "repos/$RELEASES_REPO/releases/tags/$tag" --jq '.assets[] | "\(.name) \(.digest // "")"')"
  for file; do
    grep -qxF "$(basename "$file") sha256:$(sha256 "$file")" <<<"$live" || assets+=("$file")
  done
  if ((${#assets[@]})); then
    gh release upload "$tag" --repo "$RELEASES_REPO" --clobber "${assets[@]}"
  else
    ok "$tag already holds these assets"
  fi
}
