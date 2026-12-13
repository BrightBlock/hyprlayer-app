# Sourced (bash): hl_zig <repo root> puts mise.toml's pinned Zig first on PATH and seeds Zig's
# package cache from vendor/zig-pkg, so ghostty-vt's build neither picks up another Zig nor fetches.
# PATH, not ZIG: ghostty-vt's build script reruns whenever ZIG changes.
# hl_toolchain <repo root> also puts cargo on PATH: a non-interactive ssh session often has neither mise's
# shims nor ~/.cargo/bin there, so the remote runs (remote-host.sh run, cargo xtask gate) start with it.

# mise's binary, found off PATH too: MISE_INSTALL_PATH, then where its installers put it.
hl_mise() {
  local m
  for m in "${MISE_INSTALL_PATH:-}" "$(command -v mise 2>/dev/null)" "$HOME/.local/bin/mise" \
    "$HOME/.local/share/mise/bin/mise" /usr/local/bin/mise /opt/homebrew/bin/mise; do
    [[ -n $m && -x $m ]] && { echo "$m"; return 0; }
  done
  return 1
}

# The dir mise installed Zig <pin> in: `mise where`, else mise's install dir when mise itself is not found.
hl_zig_dir() {
  local mise dir=${MISE_DATA_DIR:-$HOME/.local/share/mise}/installs/zig/$1
  if mise=$(hl_mise); then
    "$mise" where "zig@$1" 2>/dev/null
  else
    [[ -d $dir ]] && echo "$dir"
  fi
}

hl_zig() {
  local root=$1 pin dir zig cache
  pin=$(sed -n 's/^zig = "\(.*\)"/\1/p' "$root/mise.toml")
  [[ -n $pin ]] || { echo "✗ no zig pin in $root/mise.toml" >&2; return 1; }
  if [[ -n ${ZIG:-} ]]; then
    zig=$ZIG
  elif [[ $(zig version 2>/dev/null) == "$pin" ]]; then
    zig=$(command -v zig)
  elif dir=$(hl_zig_dir "$pin") && [[ -x $dir/bin/zig || -x $dir/zig ]]; then
    [[ -x $dir/bin/zig ]] && dir=$dir/bin
    export PATH="$dir:$PATH"
    zig=$dir/zig
  else
    local found="mise not found (not on PATH, nor in ~/.local/bin or MISE_INSTALL_PATH)"
    hl_mise >/dev/null && found="mise ($(hl_mise)) has no zig@$pin"
    echo "✗ Zig $pin (mise.toml's pin) is not installed: ZIG is unset, no Zig $pin is on PATH, and $found. Run \`mise install zig@$pin\` in $root, or set ZIG to a Zig $pin binary." >&2
    return 1
  fi
  [[ $("$zig" version 2>/dev/null) == "$pin" ]] || { echo "✗ $zig is Zig $("$zig" version 2>/dev/null), not $pin" >&2; return 1; }
  cache=$("$zig" env | sed -n 's/^ *\.global_cache_dir = "\(.*\)",$/\1/p')
  [[ -n $cache ]] || { echo "✗ \`$zig env\` names no global cache dir" >&2; return 1; }
  mkdir -p "$cache/p"
  cp -n "$root"/vendor/zig-pkg/*.tar.gz "$cache/p/" 2>/dev/null || true
}

hl_toolchain() {
  if [[ -x $HOME/.cargo/bin/cargo ]]; then
    export PATH="$HOME/.cargo/bin:$PATH"
  elif ! command -v cargo >/dev/null; then
    echo "✗ cargo is not on PATH or in ~/.cargo/bin: install rustup" >&2
    return 1
  fi
  hl_zig "$1"
}
