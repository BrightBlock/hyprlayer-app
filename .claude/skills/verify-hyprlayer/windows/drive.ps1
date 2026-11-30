param([string]$Data)
# The state carries non-ASCII text; the console's code page would mangle it.
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$name = (Get-Content "$Data\native-drive-socket" -Raw).Trim() -replace '^\\\\\.\\pipe\\'
$pipe = New-Object IO.Pipes.NamedPipeClientStream '.', $name, 'InOut'; $pipe.Connect(30000)
$w = New-Object IO.StreamWriter $pipe; $w.AutoFlush = $true; $r = New-Object IO.StreamReader $pipe
while ($null -ne ($op = [Console]::In.ReadLine())) { if ($op) { $w.WriteLine($op); $r.ReadLine() } }
