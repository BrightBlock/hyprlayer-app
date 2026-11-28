# Mirrors gpui-pre-windows 0.3.14 build.rs: fxc each module, then append the Rust binding.
param([string]$Dir)
$sdk = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Microsoft SDKs\Windows\v10.0').InstallationFolder
$ver = Get-ChildItem "$sdk\bin" -Directory | Where-Object { $_.Name -match '^\d+\.' } | Sort-Object { [version]$_.Name } | Select-Object -Last 1
$fxc = if ($env:GPUI_FXC_PATH) { $env:GPUI_FXC_PATH } else { "$($ver.FullName)\x64\fxc.exe" }
"fxc: $fxc $((Get-Item $fxc).VersionInfo.FileVersion)"
$out = "$Dir\shaders_bytes.rs"; Remove-Item $out -ErrorAction SilentlyContinue
foreach ($m in 'quad','opaque_quad','shadow','path_tile','underline','monochrome_sprite','subpixel_sprite','polychrome_sprite') {
  foreach ($s in @(@('vertex','vs','VERTEX','vs_4_1'), @('fragment','ps','FRAGMENT','ps_4_1'))) {
    $h = "$Dir\$($m)_$($s[1]).h"; $name = "$($m.ToUpper())_$($s[2])_BYTES"
    & $fxc /T $s[3] /E "$($m)_$($s[0])" /Fh $h /Vn $name /O3 "$Dir\shaders.hlsl" 2>$null | Out-Null
    if ($LASTEXITCODE) { throw "fxc failed for $($m)_$($s[0])" }
    $t = [IO.File]::ReadAllText($h); $t = $t.Substring($t.IndexOf('const BYTE')); $t = $t.Substring($t.IndexOf('=') + 1).Trim()
    [IO.File]::AppendAllText($out, "const $($name): &[u8] = &$($t.Replace('{','[').Replace('}',']'))`n")
  }
}
(Get-FileHash $out -Algorithm SHA256).Hash
