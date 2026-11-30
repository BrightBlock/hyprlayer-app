# Raw RPC to the run's server: stdin is the JSON args. The pipe is the newest server log's `listening on` line.
param([string]$Cmd, [string]$Logs = "$PSScriptRoot\run\srv\logs")
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false); [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$log = Get-ChildItem -LiteralPath $Logs -Filter "hyprlayer-server*.log" | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
if (-not $log) { "no server log in $Logs"; exit 1 }
$s = [IO.File]::Open($log.FullName, 'Open', 'Read', 'ReadWrite, Delete'); $r = New-Object IO.StreamReader $s; $text = $r.ReadToEnd(); $r.Close()
$m = [regex]::Matches($text, 'hyprlayer_server: listening on (\S+)')
if (-not $m.Count) { "no listening line in $($log.FullName)"; exit 1 }
# rpc.cjs's JSON.parse rejects a BOM.
$a = Join-Path $PSScriptRoot args.json; [IO.File]::WriteAllText($a, [Console]::In.ReadToEnd(), [Text.UTF8Encoding]::new($false))
node (Join-Path $PSScriptRoot rpc.cjs) $m[$m.Count - 1].Groups[1].Value $Cmd $a
