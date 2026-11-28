#!/usr/bin/env bash
# Regenerates the vendored gpui-pre-windows's prebuilt/ with fxc.exe on nexus-win: regen-shaders.sh [crate dir]
set -euo pipefail
H="$(cd "$(dirname "$0")" && pwd)"; V="${1:-$H/../vendor/gpui-pre-windows}"; D='hl-shaders'
ssh nexus-win "if not exist $D mkdir $D"
scp -q "$V"/src/*.hlsl "$H/regen-shaders.ps1" "nexus-win:$D/"
ssh nexus-win "powershell -NoProfile -ExecutionPolicy Bypass -File $D\\regen-shaders.ps1 -Dir %USERPROFILE%\\$D"
mkdir -p "$V/prebuilt"
scp -q "nexus-win:$D/shaders_bytes.rs" "$V/prebuilt/shaders_bytes.rs"
rm -f "$V"/prebuilt/*.hlsl && cp "$V"/src/*.hlsl "$V/prebuilt/"
ssh nexus-win "rmdir /s /q $D"
shasum -a 256 "$V/prebuilt/shaders_bytes.rs"
