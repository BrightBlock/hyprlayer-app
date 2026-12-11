#!/usr/bin/env bash
# Table tests for version.sh. Where Arch's vercmp is installed, it also checks the AUR spelling's order.
set -uo pipefail
V="$(dirname "$0")/version.sh"
pass=0 fail=0

expect() {
  local want=$1 got
  shift
  got=$("$V" "$@" 2>/dev/null) || got="<refused>"
  if [[ $got == "$want" ]]; then
    pass=$((pass + 1))
  else
    echo "FAIL version.sh $*: got '$got', want '$want'"
    fail=$((fail + 1))
  fi
}

expect 0.10.0rc1 pkgver 0.10.0-rc.1
expect 0.10.0 pkgver 0.10.0
expect 1.2.3rc10 pkgver 1.2.3-rc.10
expect 0.10.0 numeric 0.10.0-rc.1
expect 0.10.0rc3.1 pkgver 0.10.0-rc.3.1
expect 0.10.0 numeric 0.10.0-rc.3.1

expect -1 cmp 0.10.0-rc.1 0.10.0
expect -1 cmp 0.10.0-rc.2 0.10.0-rc.10
expect 0 cmp 0.10.0-rc.3 0.10.0-rc.3
expect 1 cmp 0.10.0 0.9.9
expect 1 cmp 0.10.0-rc.1 0.9.3
expect -1 cmp 0.10.0-rc.3 0.10.0-rc.3.1
expect -1 cmp 0.10.0-rc.3.1 0.10.0-rc.3.2
expect -1 cmp 0.10.0-rc.3.2 0.10.0-rc.3.10
expect -1 cmp 0.10.0-rc.3.10 0.10.0-rc.4
expect -1 cmp 0.10.0-rc.3.1 0.10.0
expect 0 cmp 0.10.0-rc.3.1 0.10.0-rc.3.1
expect -1 cmp 0.10.0 0.10.1-rc.1

newest() { printf '%s\n' "$@" | "$V" newest 2>/dev/null || echo "<refused>"; }
expect_newest() {
  local want=$1 got
  shift
  got=$(newest "$@")
  if [[ $got == "$want" ]]; then pass=$((pass + 1)); else echo "FAIL newest $*: got '$got', want '$want'"; fail=$((fail + 1)); fi
}
expect_newest 0.10.0-rc.2 0.9.3 0.10.0-rc.1 0.10.0-rc.2 0.9.10
expect_newest 0.10.0 0.10.0-rc.10 0.10.0 0.10.0-rc.9
expect_newest 0.9.3 0.9.3 0.9.3-beta nonsense 0.10
expect_newest 0.10.0-rc.3.1 0.10.0-rc.2 0.10.0-rc.3.1 0.10.0-rc.3
expect_newest 0.10.0-rc.4 0.10.0-rc.3.9 0.10.0-rc.4 0.10.0-rc.3
expect_newest "<refused>" server-v1.0.0 0.10

expect 0.10.0-rc.1 next rc 0.9.3
expect 0.10.0-rc.2 next rc 0.10.0-rc.1
expect 0.10.0 next promote 0.10.0-rc.2
expect 0.11.0-rc.1 next rc 0.10.0
expect 0.10.1 next patch 0.10.0
expect 0.11.0 next minor 0.10.1
expect 1.0.0 next major 0.11.0
expect 0.10.1-rc.1 next 0.10.1-rc.1 0.10.0
expect 0.10.0-rc.3.1 next 0.10.0-rc.3.1 0.10.0-rc.3
expect 0.10.0-rc.3.2 next 0.10.0-rc.3.2 0.10.0-rc.3.1
expect 0.10.0-rc.4 next rc 0.10.0-rc.3.1
expect 0.10.0 next promote 0.10.0-rc.3.1
expect "<refused>" next patch 0.10.0-rc.3.1
expect "<refused>" next 0.10.0-rc.3.1 0.10.0-rc.4
expect "<refused>" next 0.10.0-rc.3.1 0.10.0-rc.3.1
expect "<refused>" next patch 0.10.0-rc.1
expect "<refused>" next minor 0.10.0-rc.1
expect "<refused>" next promote 0.10.0
expect "<refused>" next 0.9.0 0.10.0
expect "<refused>" next 0.10.0 0.10.0
expect "<refused>" next bogus 0.10.0

for bad in 0.10.0-rc.3.0 0.10.0-rc.3.01 0.10.0-rc.3. 0.10.0-rc.3.1.1 0.10.0-rc.0 0.10.0-beta.1 01.2.3 0.10 v0.10.0 0.10.0-rc1 "0.10.0 " ""; do
  expect "<refused>" check "$bad"
done
expect "" check 0.10.0-rc.1
expect "" check 0.10.0-rc.3.1
"$V" is-rc 0.10.0-rc.1 && pass=$((pass + 1)) || { echo "FAIL is-rc 0.10.0-rc.1"; fail=$((fail + 1)); }
"$V" is-rc 0.10.0-rc.3.1 && pass=$((pass + 1)) || { echo "FAIL is-rc 0.10.0-rc.3.1"; fail=$((fail + 1)); }
"$V" is-rc 0.10.0 2>/dev/null && { echo "FAIL is-rc 0.10.0"; fail=$((fail + 1)); } || pass=$((pass + 1))

expect hyprlayer-desktop_0.10.0-rc.1_aarch64.dmg asset dmg 0.10.0-rc.1
expect hyprlayer-desktop_0.10.0-rc.1_aarch64.app.tar.gz asset app-tarball 0.10.0-rc.1
expect hyprlayer-desktop_0.10.0-rc.1_x64-setup.exe asset setup 0.10.0-rc.1
expect hyprlayer-desktop_0.10.0-rc.1_amd64.deb asset deb 0.10.0-rc.1
expect hyprlayer-desktop-0.10.0-rc.1.x86_64.rpm asset rpm 0.10.0-rc.1
expect hyprlayer-desktop_0.10.0-rc.3.1_x64-setup.exe asset setup 0.10.0-rc.3.1
expect hyprlayer-desktop-0.10.0-rc.3.1.x86_64.rpm asset rpm 0.10.0-rc.3.1
expect "<refused>" asset zip 0.10.0

if command -v vercmp >/dev/null; then
  order() {
    local got
    got=$(vercmp "$("$V" pkgver "$1")" "$("$V" pkgver "$2")")
    if [[ $got == -1 ]]; then pass=$((pass + 1)); else echo "FAIL vercmp: $1 should sort below $2"; fail=$((fail + 1)); fi
  }
  order 0.10.0-rc.1 0.10.0
  order 0.10.0-rc.2 0.10.0-rc.10
  order 0.10.0 0.10.1-rc.1
  order 0.9.3 0.10.0-rc.1
  order 0.10.0-rc.3 0.10.0-rc.3.1
  order 0.10.0-rc.3.1 0.10.0-rc.3.2
  order 0.10.0-rc.3.2 0.10.0-rc.3.10
  order 0.10.0-rc.3.10 0.10.0-rc.4
  order 0.10.0-rc.3.1 0.10.0
else
  echo "vercmp not installed: skipped the AUR order checks"
fi

echo "version.test.sh: $pass passed, $fail failed"
[[ $fail == 0 ]]
