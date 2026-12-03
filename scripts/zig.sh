# Sourced (bash): hl_zig <repo root> puts mise.toml's pinned Zig first on PATH and seeds Zig's
# package cache from vendor/zig-pkg, so ghostty-vt's build neither picks up another Zig nor fetches.
# PATH, not ZIG: ghostty-vt's build script reruns whenever ZIG changes.
hl_zig() {
  local root=$1 pin dir zig cache
  pin=$(sed -n 's/^zig = "\(.*\)"/\1/p' "$root/mise.toml")
  [[ -n $pin ]] || { echo "✗ no zig pin in $root/mise.toml" >&2; return 1; }
  if [[ -n ${ZIG:-} ]]; then
    zig=$ZIG
  elif [[ $(zig version 2>/dev/null) == "$pin" ]]; then
    zig=$(command -v zig)
  elif dir=$(mise where "zig@$pin" 2>/dev/null) && [[ -x $dir/bin/zig || -x $dir/zig ]]; then
    [[ -x $dir/bin/zig ]] && dir=$dir/bin
    export PATH="$dir:$PATH"
    zig=$dir/zig
  else
    echo "✗ Zig $pin (mise.toml's pin) is not installed: run \`mise install zig@$pin\` in $root, or set ZIG to a Zig $pin binary." >&2
    return 1
  fi
  [[ $("$zig" version 2>/dev/null) == "$pin" ]] || { echo "✗ $zig is Zig $("$zig" version 2>/dev/null), not $pin" >&2; return 1; }
  cache=$("$zig" env | sed -n 's/^ *\.global_cache_dir = "\(.*\)",$/\1/p')
  [[ -n $cache ]] || { echo "✗ \`$zig env\` names no global cache dir" >&2; return 1; }
  mkdir -p "$cache/p"
  cp -n "$root"/vendor/zig-pkg/*.tar.gz "$cache/p/" 2>/dev/null || true
}
