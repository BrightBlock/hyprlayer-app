param([string]$Path, [string]$Text)
[IO.File]::AppendAllText($Path, "$Text`n")
