#!/usr/bin/env bash
# Regenerates the vendored gpui-pre-windows's prebuilt/ with fxc.exe on the Windows test host: regen-shaders.sh [crate dir]
set -euo pipefail
H="$(cd "$(dirname "$0")" && pwd)"; . "$H/hosts.sh"; hl_need HL_WINDOWS_HOST; W=$HL_WINDOWS_HOST; V="${1:-$H/../vendor/gpui-pre-windows}"; D='hl-shaders'
ssh "$W" "if not exist $D mkdir $D"
scp -q "$V"/src/*.hlsl "$H/regen-shaders.ps1" "$W:$D/"
ssh "$W" "powershell -NoProfile -ExecutionPolicy Bypass -File $D\\regen-shaders.ps1 -Dir %USERPROFILE%\\$D"
mkdir -p "$V/prebuilt"
scp -q "$W:$D/shaders_bytes.rs" "$V/prebuilt/shaders_bytes.rs"
rm -f "$V"/prebuilt/*.hlsl && cp "$V"/src/*.hlsl "$V/prebuilt/"
ssh "$W" "rmdir /s /q $D"
shasum -a 256 "$V/prebuilt/shaders_bytes.rs"
