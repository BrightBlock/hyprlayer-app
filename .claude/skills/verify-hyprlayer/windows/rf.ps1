param([string]$Path)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
# Shared read, so a log the server holds open can be read.
$s = [IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite, Delete'); $r = New-Object IO.StreamReader $s
[Console]::Out.Write($r.ReadToEnd()); $r.Close()
