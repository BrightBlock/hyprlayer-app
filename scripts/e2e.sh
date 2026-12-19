#!/usr/bin/env bash
# E2E runs for agents. `affected` runs the scenarios this branch's own changes reach
# (crates/hyprlayer-e2e/affected.toml), `full` runs them all, `list` prints the choice.
# Both reuse a server built once per main commit while the branch leaves the server alone.
#
#   scripts/e2e.sh affected|full [nextest args…]
#     On macOS, full runs everything but the gpui half on the Linux test host, at once with the gpui half here;
#     E2E_HOST=local runs it all here.
#   scripts/e2e.sh containers [nextest args…]   # the --run-ignored container tier, on the Linux test host (its Docker)
#   scripts/e2e.sh list
#   scripts/e2e.sh check         # every line of affected.toml names a tracked file and real tests (cargo xtask lint)
#   scripts/e2e.sh server        # resolve (or build) the shared server and print its path
# Scenario names and SHA dirs never hold whitespace, so word splitting them is safe.
# shellcheck disable=SC2045,SC2046,SC2206,SC2207
set -euo pipefail

self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
root=$(git rev-parse --show-toplevel)
cd "$root"
e2e=crates/hyprlayer-e2e
map=$e2e/affected.toml
cache=${XDG_CACHE_HOME:-$HOME/.cache}/hyprlayer-e2e
keep=3
server_inputs=(crates/hyprlayer-server crates/hyprlayer-core crates/hyprlayer-models
  crates/hyprlayer-proto crates/ghostty-vt Cargo.toml Cargo.lock .cargo
  rust-toolchain rust-toolchain.toml mise.toml)

say() { echo "e2e: $*" >&2; }
die() { say "$*"; exit 1; }

base() {
  git fetch -q origin main 2>/dev/null || say "fetch failed; diffing against the local origin/main"
  git merge-base origin/main HEAD
}

# The branch's own changes, committed or not: a merge of main adds nothing past the merge base.
changed() {
  { git diff --name-only --no-renames "$1"; git ls-files --others --exclude-standard; } | sort -u
}

globs=() tests=()
load_map() {
  local i n line names re='^"([^"]+)"[[:space:]]*=[[:space:]]*\[(.*)\]'
  while IFS= read -r line; do
    [[ $line =~ $re ]] || continue
    globs+=("${BASH_REMATCH[1]}")
    tests+=("$(tr -d '",' <<<"${BASH_REMATCH[2]}")")
  done <"$map"
  # Expand `@group` references; a group line itself is no glob.
  local -a kept_globs=() kept_tests=()
  for i in "${!globs[@]}"; do
    [[ ${globs[i]} == @* ]] && continue
    names=
    for n in ${tests[i]}; do
      if [[ $n == @* ]]; then n=$(group "$n") || exit 1; fi
      names+=" $n"
    done
    kept_globs+=("${globs[i]}") kept_tests+=("$names")
  done
  globs=("${kept_globs[@]}") tests=("${kept_tests[@]}")
  local t stale=()
  for i in "${!globs[@]}"; do
    [[ -n $(git ls-files -- "${globs[i]}" | head -1) ]] || stale+=("${globs[i]}")
    for t in ${tests[i]}; do
      [[ -f $e2e/tests/$t.rs ]] || stale+=("${globs[i]} names $t, which has no $e2e/tests/$t.rs")
    done
  done
  ((${#stale[@]} == 0)) && return
  say "$map is stale: a file or test it names was moved or deleted. Retarget each line to where the code lives now, or remove it:"
  printf '  %s\n' "${stale[@]}" >&2
  exit 1
}

group() {
  local i
  for i in "${!globs[@]}"; do [[ ${globs[i]} == "$1" ]] && { echo "${tests[i]}"; return; }; done
  die "$map: no group $1"
}

# A changed golden runs the scenario that names it.
golden_owner() {
  grep -l -- "\"$(basename "$1" .json)\"" "$e2e"/tests/*.rs 2>/dev/null | xargs -n1 basename 2>/dev/null | sed 's/\.rs$//'
}

# The scenarios a test binary's root (tests/e2e.rs, tests/e2e_gpui.rs) declares, one `mod` line each.
root_mods() { sed -nE 's/^mod ([a-z0-9_]+);.*/\1/p'; }

# A root's added `mod` lines run those scenarios; any other change to it (a cfg, a removed mod) runs the full tier.
root_tests() {
  local was others='^mod [a-z0-9_]+;'
  was=$(git show "$1:$2" 2>/dev/null) || { root_mods <"$2"; return; }
  if [[ $(grep -vE "$others" <<<"$was") != "$(grep -vE "$others" "$2")" ||
    -n $(comm -23 <(root_mods <<<"$was" | sort) <(root_mods <"$2" | sort)) ]]; then
    say "$2 changed beyond added mod lines"
    echo full
    return
  fi
  comm -13 <(root_mods <<<"$was" | sort) <(root_mods <"$2" | sort)
}

gpui_tests() { root_mods <"$e2e/tests/e2e_gpui.rs"; }

# Prints the scenarios to run, one per line, or `full` when a change falls outside the map.
select_tests() {
  local f i hit owners
  load_map
  while IFS= read -r f; do
    case $f in
      "$e2e"/tests/e2e.rs | "$e2e"/tests/e2e_gpui.rs) [[ -f $f ]] && { root_tests "$1" "$f"; continue; } ;;
      "$e2e"/tests/*.rs) [[ -f $f ]] && basename "$f" .rs; continue ;;
      "$e2e"/golden/*.json)
        owners=$(golden_owner "$f")
        [[ -n $owners ]] && { echo "$owners"; continue; } ;;
    esac
    hit=
    for i in "${!globs[@]}"; do
      # shellcheck disable=SC2053 # the glob is the pattern
      [[ $f == ${globs[i]} ]] && { hit=1; tr ' ' '\n' <<<"${tests[i]}"; }
    done
    [[ -n $hit ]] || { say "$f is outside $map"; echo full; }
  done < <(changed "$1") | sed '/^$/d' | sort -u
}

touches_server() {
  local f p
  while IFS= read -r f; do
    for p in "${server_inputs[@]}"; do
      [[ $f == "$p" || $f == "$p"/* ]] && return 0
    done
  done < <(changed "$1")
  return 1
}

# The last main commit that changed the server's inputs: branches on different merge bases share it.
server_key() { git rev-list -1 "$1" -- "${server_inputs[@]}"; }

# Under the lock: build $1 unless a run we waited on already did, then prune all but the newest $keep.
build_locked() {
  local key=$1 out=$cache/server/$1 src=$cache/src start=$SECONDS d
  if [[ -x $out/hyprlayer-server ]]; then
    say "server $key reused (built while we waited)"
    touch "$out"
    return
  fi
  say "building server $key in $src"
  [[ -d $src/.git ]] || git clone -q --no-checkout "$(git rev-parse --path-format=absolute --git-common-dir)" "$src"
  git -C "$src" fetch -q "$(git rev-parse --path-format=absolute --git-common-dir)" "+refs/remotes/origin/main:refs/remotes/origin/main"
  git -C "$src" -c advice.detachedHead=false checkout -q --force --detach "$key"
  # From the worktree, not $src: mise refuses an untrusted mise.toml, and $src's .cargo matches ours.
  cargo build -q -p hyprlayer-server --bin hyprlayer-server \
    --manifest-path "$src/Cargo.toml" --target-dir "$cache/target"
  mkdir -p "$out"
  cp "$cache/target/debug/hyprlayer-server" "$out/.hyprlayer-server.tmp"
  mv "$out/.hyprlayer-server.tmp" "$out/hyprlayer-server"
  say "server $key built in $((SECONDS - start))s"
  for d in $(ls -t "$cache/server"); do
    [[ $d =~ ^[0-9a-f]{40}$ ]] || continue
    ((keep-- > 0)) && continue
    say "pruning server $d"
    rm -rf -- "${cache:?}/server/${d:?}"
  done
}

# The shared server's path, or nothing when the branch changes the server and must build its own.
shared_server() {
  local base=$1 key bin
  [[ -n ${HYPRLAYER_E2E_SERVER_BIN:-} ]] && { echo "$HYPRLAYER_E2E_SERVER_BIN"; return; }
  if touches_server "$base"; then
    say "branch changes the server; tests build their own"
    return
  fi
  key=$(server_key "$base")
  bin=$cache/server/$key/hyprlayer-server
  if [[ -x $bin ]]; then
    say "server $key reused"
    touch "$cache/server/$key"
    echo "$bin"
    return
  fi
  mkdir -p "$cache/server"
  # perl: macOS has no flock(1). The kernel drops the lock if this run dies mid-build.
  perl -MFcntl=:flock -e '
    open(my $l, ">>", shift) or die "lock: $!\n";
    flock($l, LOCK_EX | LOCK_NB) or do { print STDERR "e2e: waiting for another run'"'"'s server build\n"; flock($l, LOCK_EX) };
    exit(system(@ARGV) >> 8);
  ' "$cache/server/.lock" "$self" __build "$key" >&2
  [[ -x $bin ]] || die "no server at $bin"
  echo "$bin"
}

# A filterset admitting the named scenarios: each is a module of its binary, so its tests are `<scenario>::…`.
scenarios() { printf 'test(/^(%s)::/)' "$(tr ' ' '|' <<<"$*")"; }

# One nextest invocation per line, `<args>\t<filterset>`: plain scenarios skip compiling the GPUI crates.
invocations() {
  local -a gpui=($(gpui_tests)) plain=() ui=()
  local t base="nextest run -p hyprlayer-e2e"
  if [[ $1 == full ]]; then
    printf '%s\t\n' "$base --test e2e" "$base --features gpui --test e2e_gpui"
    return 0
  fi
  for t in "$@"; do
    if [[ " ${gpui[*]} " == *" $t "* ]]; then ui+=("$t"); else plain+=("$t"); fi
  done
  ((${#plain[@]})) && printf '%s\t%s\n' "$base --test e2e" "$(scenarios "${plain[@]}")"
  ((${#ui[@]})) && printf '%s\t%s\n' "$base --features gpui --test e2e_gpui" "$(scenarios "${ui[@]}")"
  return 0
}

# The caller's nextest args, with its -E filtersets apart: nextest ORs several -E, so they would widen a selection.
user_filters=() user_args=()
split_args() {
  user_filters=() user_args=()
  while (($#)); do
    case $1 in
      -E | --filterset | --filter-expr) user_filters+=("$2"); shift 2 ;;
      -E=* | --filterset=* | --filter-expr=*) user_filters+=("${1#*=}"); shift ;;
      -E?*) user_filters+=("${1#-E}"); shift ;;
      *) user_args+=("$1"); shift ;;
    esac
  done
}

# The one filterset for a selection: the caller's -E filtersets, ORed among themselves, narrow it.
filterset() {
  local user=
  ((${#user_filters[@]})) && user=$(printf ' | (%s)' "${user_filters[@]}") && user=${user:3}
  if [[ -n $1 && -n $user ]]; then echo "($1) & ($user)"; else echo "$1$user"; fi
}

# A command line as it would be typed, quoted where the shell needs it.
quoted() {
  local a out=()
  for a; do
    if [[ $a =~ ^[A-Za-z0-9_./=:@,+-]+$ ]]; then out+=("$a"); else out+=("'${a//\'/\'\\\'\'}'"); fi
  done
  echo "${out[*]}"
}

# Each step's cargo JSON messages go to prune-target, which then knows which units the step still uses. Not under
# --no-capture, where the tests' stdout is nextest's.
messages() { echo "${CARGO_TARGET_DIR:-$root/target}/hl-prune-$1.jsonl"; }
records() { [[ " $* " != *" --no-capture "* && " $* " != *" --nocapture "* ]]; }
record() { cargo xtask prune-target --record "$1" >&2 || say "prune-target could not record $1"; }

# leg <invocation> <filterset>: sets leg to the cargo command and leg_out to its messages' file (or empty). e2e.sh's
# flags go right after `nextest run`, ahead of any `--` the caller passes.
leg=() leg_out=
leg() {
  local -a words
  read -ra words <<<"$1"
  leg=(cargo "${words[@]:0:2}") leg_out=
  if records ${user_args[@]+"${user_args[@]}"}; then
    leg+=(--cargo-message-format json-render-diagnostics)
    leg_out=$(messages "e2e.sh-${1##* }")
  fi
  leg+=("${words[@]:2}")
  [[ -z $2 ]] || leg+=(-E "$2")
  leg+=(${user_args[@]+"${user_args[@]}"})
}
shown() { echo "$(quoted "${leg[@]}")${leg_out:+ >$(quoted "$leg_out")}"; }

# Cargo keeps every unit graph it ever built: drop the ones no step uses any more so target/ stays bounded.
prune() { cargo xtask prune-target >&2 || say "prune-target failed; target/ keeps its stale units"; }

# run <base> <scenario…|full> -- <nextest args…>; runs every invocation, fails if any failed.
run() {
  local base=$1 bin line f rc matched=0 status=0
  shift
  local -a sel=()
  while [[ $# -gt 0 && $1 != -- ]]; do sel+=("$1"); shift; done
  [[ ${1:-} == -- ]] && shift
  split_args "$@"
  bin=$(shared_server "$base")
  [[ -n $bin ]] && export HYPRLAYER_E2E_SERVER_BIN=$bin
  mkdir -p "${CARGO_TARGET_DIR:-$root/target}"
  while IFS=$'\t' read -r line f <&3; do
    leg "$line" "$(filterset "$f")"
    say "$(shown)"
    if [[ -z $leg_out ]]; then
      if "${leg[@]}"; then rc=0; else rc=$?; fi
    else
      if "${leg[@]}" >"$leg_out"; then rc=0; else rc=$?; fi
      ((rc != 0)) || record "e2e.sh-${line##* }"
    fi
    # nextest exits 4 when no test matches: a leg the caller's -E empties, which only fails if every leg is empty.
    if ((rc == 4 && ${#user_filters[@]})); then
      say "the -E filter matches no test in ${line##* }"
    else
      matched=1
      ((rc == 0)) || status=$rc
    fi
  done 3< <(invocations "${sel[@]}")
  ((matched)) || { say "the -E filter matches no test${remote_too:+ here}"; status=4; }
  run_matched=$matched
  prune
  return $status
}

# As journey.rs compares them: JSON values, key order aside (gpui's preserve_order reorders keys). Each scalar
# carries its type, as serde_json's Value does: Python alone holds true == 1 and 1 == 1.0.
same_json() {
  python3 -c '
import json, sys
def typed(v):
    if isinstance(v, dict): return {k: typed(x) for k, x in v.items()}
    if isinstance(v, list): return [typed(x) for x in v]
    return (type(v).__name__, v)
read = lambda p: typed(json.load(open(p)))
sys.exit(read(sys.argv[1]) != read(sys.argv[2]))' "$1" "$2"
}

# full on the Linux test host: every invocation there (Linux's gpui leg included), and the gpui one here, at once.
# The tests compare with their goldens there; the reports land in target/e2e/remote and are compared here too.
remote_full() {
  local base=$1 nd=$root/scripts/remote-host.sh lines line cmd status=0 remote=0 r g
  shift
  lines=$(invocations full | cut -f1)
  say "remote: $(tr '\n' ';' <<<"$lines")"
  split_args "$@"
  cmd="s=0 m=0"
  while IFS= read -r line; do cmd+=$'\n'$(remote_step "$line" "$(filterset "")"); done <<<"$lines"
  "$nd" run "$cmd"$'\n'"$remote_end" >"$root/target/e2e-remote.log" 2>&1 &
  r=$!
  say "remote log: target/e2e-remote.log"
  # shellcheck disable=SC2086
  remote_too=1 run "$base" $(gpui_tests) -- "$@" || status=$?
  wait "$r" || remote=$?
  # Each side exits 4 when the caller's -E matches none of its tests: the run fails so only if both do.
  if ((status == 4 && !run_matched && remote == 4)); then
    say "the -E filter matches no test here or on the test host"
    remote=0
  elif ((status == 4 && !run_matched)); then
    status=0
  elif ((remote == 4 && ${#user_filters[@]})); then
    remote=0
  fi
  mkdir -p "$root/target/e2e/remote"
  "$nd" fetch target/e2e/ "$root/target/e2e/remote/" --exclude cli-assets/ --exclude 'linux*/' --exclude remote/ || true
  [[ -z ${HYPRLAYER_E2E_BLESS:-} ]] || "$nd" fetch crates/hyprlayer-e2e/golden/ "$root/$e2e/golden/"
  for r in "$root"/target/e2e/remote/*/report.json; do
    g=$root/$e2e/golden/$(basename "$(dirname "$r")").json
    [[ ! -f $g ]] || same_json "$r" "$g" || { say "remote: $r differs from $g"; remote=1; }
  done
  tail -n 40 "$root/target/e2e-remote.log" | grep -E '^ *(Summary|FAIL|SIGSEGV|TIMEOUT)' >&2 || true
  ((remote == 0)) || { say "The remote run failed; see target/e2e-remote.log"; status=1; }
  return $status
}

# remote_step <invocation> <filterset>: run()'s leg for a shell on the test host, in its tree. It records the leg's
# units when it passes, sets s=1 when it fails and m=1 when it matched a test; remote_end exits.
remote_step() {
  local cmd empty=false msgs="\"\${CARGO_TARGET_DIR:-target}/hl-prune-e2e.sh-${1##* }.jsonl\""
  leg "$1" "$2"
  cmd=$(printf ' %q' "${leg[@]}")
  ((${#user_filters[@]})) && empty='[ $r = 4 ]'
  if [[ -n $leg_out ]]; then
    printf '%s\n' 'mkdir -p "${CARGO_TARGET_DIR:-target}" || s=1'
    cmd="$cmd >$msgs"
  fi
  printf '%s\n' "if$cmd; then m=1${leg_out:+; cargo xtask prune-target --record e2e.sh-${1##* }}; else r=\$?; $empty || { s=1; m=1; }; fi"
}
remote_end='cargo xtask prune-target
[ $m = 1 ] || { echo "e2e: the -E filter matches no test on the test host" >&2; s=4; }
exit $s'


selection() {
  local sel
  sel=$(select_tests "$1") || exit 1
  if grep -qx full <<<"$sel"; then echo full; else echo "$sel"; fi
}

. "$root/scripts/zig.sh"

cmd=${1:-}
shift || true
case $cmd in
  affected)
    hl_zig "$root"
    b=$(base)
    sel=$(selection "$b")
    [[ -z $sel ]] && { say "no scenario covers this branch's changes"; exit 0; }
    say "running: $(echo $sel)"
    run "$b" $sel -- "$@"
    ;;
  full)
    hl_zig "$root"
    if [[ $(uname -s) == Darwin && ${E2E_HOST:-} != local ]]; then
      remote_full "$(base)" "$@"
    else
      run "$(base)" full -- "$@"
    fi
    ;;
  list)
    b=$(base)
    sel=$(selection "$b")
    [[ -z $sel ]] && { say "no scenario covers this branch's changes"; exit 0; }
    echo "$sel"
    split_args "$@"
    invocations $sel | while IFS=$'\t' read -r line f; do
      leg "$line" "$(filterset "$f")"
      shown >&2
    done
    ;;
  containers)
    # .config/nextest.toml's docker group: the remote_* scenarios, ssh_sign_in and remote_login_shell.
    split_args "$@"
    f=$(filterset 'test(/^remote_/) | test(=server_memory::remote_server_memory) | test(/^ssh_sign_in::/)')
    "$root/scripts/remote-host.sh" run "s=0 m=0
$(remote_step "nextest run -p hyprlayer-e2e --run-ignored only --test e2e" "$f")
$remote_end"
    ;;
  check) load_map && say "$map: ${#globs[@]} paths, all tracked" ;;
  server) hl_zig "$root" && shared_server "$(base)" ;;
  __build) hl_zig "$root" && build_locked "$1" ;;
  *) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac
