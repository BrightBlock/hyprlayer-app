#!/usr/bin/env bash
# The desktop release's version spellings, so every build and publish script names versions and assets alike.
#   version.sh current              crates/hyprlayer-desktop/Cargo.toml's version
#   version.sh check <v>            fails unless <v> is x.y.z, x.y.z-rc.N or x.y.z-rc.N.M (a point release of rc.N)
#   version.sh is-rc <v>            succeeds for x.y.z-rc.N and x.y.z-rc.N.M
#   version.sh pkgver <v>           AUR pkgver: 0.10.0-rc.1 -> 0.10.0rc1, 0.10.0-rc.3.1 -> 0.10.0rc3.1; vercmp orders both below 0.10.0
#   version.sh numeric <v>          x.y.z, for NSIS's four-part VIProductVersion (x.y.z.0)
#   version.sh cmp <a> <b>          -1, 0 or 1 by semver precedence
#   version.sh newest               the greatest x.y.z[-rc.N[.M]] on stdin, one per line; other lines are skipped
#   version.sh next <bump> <newest> what a cut of <bump> (rc|promote|patch|minor|major|x.y.z[-rc.N[.M]]) makes after <newest>
#   version.sh asset <kind> <v>     a release asset's file name: dmg|app-tarball|setup|deb|rpm
set -euo pipefail
export LC_ALL=C

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SEMVER='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.([1-9][0-9]*)(\.([1-9][0-9]*))?)?$'

die() { echo "version.sh: $*" >&2; exit 1; }

parse() {
  [[ $1 =~ $SEMVER ]] || die "'$1' is not x.y.z, x.y.z-rc.N or x.y.z-rc.N.M"
  MAJ=${BASH_REMATCH[1]} MIN=${BASH_REMATCH[2]} PAT=${BASH_REMATCH[3]} RC=${BASH_REMATCH[5]} RCPOINT=${BASH_REMATCH[7]}
}

# Fixed-width, so plain string order is precedence order: rc.N < rc.N.1 < rc.N+1, and a final sorts above its RCs.
sort_key() {
  parse "$1"
  if [[ -n $RC ]]; then
    printf '%06d.%06d.%06d.0.%06d.%06d\n' "$MAJ" "$MIN" "$PAT" "$RC" "${RCPOINT:-0}"
  else
    printf '%06d.%06d.%06d.1.000000.000000\n' "$MAJ" "$MIN" "$PAT"
  fi
}

cmp() {
  local a b
  a=$(sort_key "$1")
  b=$(sort_key "$2")
  if [[ $a < $b ]]; then echo -1; elif [[ $a == "$b" ]]; then echo 0; else echo 1; fi
}

newest() {
  local v best=
  while IFS= read -r v; do
    [[ $v =~ $SEMVER ]] || continue
    if [[ -z $best || $(cmp "$v" "$best") == 1 ]]; then best=$v; fi
  done
  [[ -n $best ]] || die "no x.y.z[-rc.N[.M]] version on stdin"
  echo "$best"
}

next() {
  local bump=$1 newest=$2
  parse "$newest"
  case $bump in
    rc)
      if [[ -n $RC ]]; then echo "$MAJ.$MIN.$PAT-rc.$((RC + 1))"; else echo "$MAJ.$((MIN + 1)).0-rc.1"; fi ;;
    promote)
      [[ -n $RC ]] || die "$newest is not a release candidate, so there is nothing to promote"
      echo "$MAJ.$MIN.$PAT" ;;
    patch | minor | major)
      [[ -z $RC ]] || die "$newest is a release candidate: promote it or cut another rc"
      case $bump in
        patch) echo "$MAJ.$MIN.$((PAT + 1))" ;;
        minor) echo "$MAJ.$((MIN + 1)).0" ;;
        major) echo "$((MAJ + 1)).0.0" ;;
      esac ;;
    *)
      parse "$bump"
      [[ $(cmp "$bump" "$newest") == 1 ]] || die "$bump is not above $newest"
      echo "$bump" ;;
  esac
}

# ASCII and the semver spelling: GitHub rewrites ~ and spaces in asset names.
asset() {
  parse "$2"
  local p
  p=$(. "$ROOT/packaging/desktop/names.env" && echo "$ASSET_PREFIX")
  case $1 in
    dmg) echo "${p}_$2_aarch64.dmg" ;;
    app-tarball) echo "${p}_$2_aarch64.app.tar.gz" ;;
    setup) echo "${p}_$2_x64-setup.exe" ;;
    deb) echo "${p}_$2_amd64.deb" ;;
    rpm) echo "$p-$2.x86_64.rpm" ;;
    *) die "unknown asset kind '$1' (dmg, app-tarball, setup, deb, rpm)" ;;
  esac
}

current() {
  local v
  v=$(sed -nE 's/^version = "(.*)"$/\1/p' "$ROOT/crates/hyprlayer-desktop/Cargo.toml" | head -n1)
  [[ -n $v ]] || die "crates/hyprlayer-desktop/Cargo.toml has no version line of its own"
  parse "$v"
  echo "$v"
}

cmd=${1:-}
shift || true
case $cmd in
  current) current ;;
  check) parse "${1:-}" ;;
  is-rc) parse "${1:-}"; [[ -n $RC ]] ;;
  pkgver) parse "${1:-}"; echo "$MAJ.$MIN.$PAT${RC:+rc$RC}${RCPOINT:+.$RCPOINT}" ;;
  numeric) parse "${1:-}"; echo "$MAJ.$MIN.$PAT" ;;
  cmp) [[ $# == 2 ]] || die "usage: cmp <a> <b>"; cmp "$1" "$2" ;;
  newest) newest ;;
  next) [[ $# == 2 ]] || die "usage: next <bump> <newest>"; next "$1" "$2" ;;
  asset) [[ $# == 2 ]] || die "usage: asset <kind> <version>"; asset "$1" "$2" ;;
  *) sed -n '2,11p' "$0" >&2; exit 2 ;;
esac
