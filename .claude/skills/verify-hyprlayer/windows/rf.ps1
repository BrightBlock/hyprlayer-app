param([string]$Path)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::Out.Write([IO.File]::ReadAllText($Path))
