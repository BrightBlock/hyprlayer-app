# Sourced by each verify-*/check.sh. `tlc_run FN [args]` runs FN (the script's TLC loop, which writes $out)
# on the Linux test host (HL_LINUX_HOST) by default and fetches $out back; TLC_HOST=local runs it here, TLC_HOST=<host> elsewhere.
# The caller sets $here and $out first and compares $out/result.txt with expected.txt itself.

tlc_ssh="ssh -o UserKnownHostsFile=$HOME/.cache/hyprlayer/linux-test-host-known-hosts -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=10 -p ${TLC_SSH_PORT:-22}"

tlc_setup() {
  tlc_pin='http:tla2tools[url=https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar,checksum=sha256:936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88]@1.7.4'
  if [ -z "${TLA2TOOLS:-}" ]; then
    mise install --quiet "$tlc_pin" >/dev/null
    TLA2TOOLS=$(mise where "$tlc_pin")/tla2tools.jar
  fi
  java=${JAVA:-java}
  # A mise `java` shim with no version set (or none on a non-interactive PATH) fails; fall back to an installed one.
  if [ -z "${JAVA:-}" ] && ! "$java" -version >/dev/null 2>&1; then
    java=$(ls -d "${MISE_DATA_DIR:-$HOME/.local/share/mise}"/installs/java/*/bin/java 2>/dev/null | tail -1)
  fi
  # A shared machine: a quarter of the cores (at least 2) and a fixed heap, so TLC can't swamp or swap it.
  cores=$(getconf _NPROCESSORS_ONLN)
  workers=${TLC_WORKERS:-$(( cores / 4 > 2 ? cores / 4 : 2 ))}
  jvm="-Xmx${TLC_HEAP:-6g} -XX:+UseParallelGC -XX:ParallelGCThreads=$workers"
}

# What setsid --wait does, for a host without setsid(1) (macOS): an ssh command's shell leads its
# session already, so fork, give the child a session of its own, and exit with its status.
tlc_setsid_pl='my $p = fork // die "fork: $!"; if ($p) { waitpid $p, 0; exit($? & 127 ? 128 + ($? & 127) : $? >> 8) } POSIX::setsid() > 0 or die "setsid: $!"; exec { $ARGV[0] } @ARGV or die "exec $ARGV[0]: $!"'

tlc_quote() {
  printf "'%s' " "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

tlc_run() {
  fn=$1
  shift
  # The remote copy runs with TLC_HOST=local and has no hosts.sh beside it.
  if [ -z "${TLC_HOST:-}" ]; then
    . "$here/../../../scripts/hosts.sh"
    hl_need HL_LINUX_HOST || { echo "or run on this machine with TLC_HOST=local" >&2; exit 2; }
    TLC_HOST=${HL_LINUX_USER:+$HL_LINUX_USER@}$HL_LINUX_HOST
  fi
  case $TLC_HOST in
    local) tlc_setup; "$fn" "$@" ;;
    *) tlc_remote "$TLC_HOST" "$@" ;;
  esac
  # The remote side of tlc_remote: the Mac compares.
  [ -z "${TLC_LOOP_ONLY:-}" ] || exit 0
}

# Copies the skill to a fresh ~/tlc/<skill>.XXXXXX on $1 (so concurrent runs never share a dir), runs this
# check.sh there with 16 workers and a 24g heap, and fetches its logs into $out. No fallback to this machine.
tlc_remote() {
  host=$1
  shift
  skill=$(basename "$here")
  mkdir -p "$HOME/.cache/hyprlayer"
  if ! run=$($tlc_ssh "$host" "mkdir -p tlc && mktemp -d tlc/$skill.XXXXXX"); then
    echo "TLC host $host is unreachable. Run on this machine with TLC_HOST=local." >&2
    exit 2
  fi
  name=${run#tlc/}
  trap 'tlc_clean' EXIT
  trap 'exit 130' INT TERM
  rsync -a -e "$tlc_ssh" "$here/" "$host:$run/$skill/"
  rsync -a -e "$tlc_ssh" "$here/../tlc.sh" "$host:$run/tlc.sh"
  env=
  if [ -n "${SRC:-}" ]; then
    rsync -a -e "$tlc_ssh" "$SRC/" "$host:$run/src/"
    env="SRC=$run/src"
  fi
  args=
  n=0
  for arg in "$@"; do
    if [ -f "$arg" ]; then
      n=$((n + 1))
      copy=$run/arg$n.$(basename "$arg" | tr -c 'A-Za-z0-9._\n-' _)
      rsync -a -e "$tlc_ssh" "$arg" "$host:$copy"
      arg=$copy
    fi
    args="$args$(tlc_quote "$arg")"
  done
  # A relative path on the remote resolves against its $HOME.
  # Its own process group, recorded, so tlc_clean can stop the TLC runs if this side is interrupted.
  $tlc_ssh "$host" "cd && if command -v setsid >/dev/null 2>&1; then set -- setsid --wait; else set -- perl -MPOSIX -e '$tlc_setsid_pl' --; fi && \
    exec \"\$@\" sh -c 'echo \$\$ > $run/pgid && exec \"\$@\"' sh env TLC_HOST=local TLC_LOOP_ONLY=1 \
    TLC_WORKERS=${TLC_WORKERS:-16} TLC_HEAP=${TLC_HEAP:-24g} OUT=\$HOME/$run/out $env sh $run/$skill/check.sh $args" &
  # sh runs a trap only once its foreground child exits; a background ssh lets a TERM stop this run at once.
  wait $! || true
  rsync -a --exclude states/ -e "$tlc_ssh" "$host:$run/out/" "$out/"
}

tlc_clean() {
  case $name in
    *[!A-Za-z0-9._-]*) ;;
    verify-*.??????) $tlc_ssh "$host" "d=\${HOME:?}/tlc/$name; [ ! -s \$d/pgid ] || kill -- -\$(cat \$d/pgid) 2>/dev/null; rm -rf -- \"\$d\"" ;;
  esac
}
