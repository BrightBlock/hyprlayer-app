# Prints what each client has stored as the last release notes seen. Reads only.
# Tauri keeps it in WebView2 localStorage (the last write in the leveldb files wins); GPUI in a file.
$leveldb = "$env:LOCALAPPDATA\ai.brightblock.hyprlayer\EBWebView\Default\Local Storage\leveldb"
$values = @(Get-ChildItem $leveldb -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in '.ldb', '.log' } | Sort-Object LastWriteTimeUtc |
    ForEach-Object {
      $stream = [IO.File]::Open($_.FullName, 'Open', 'Read', 'ReadWrite')
      $text = (New-Object IO.StreamReader($stream, [Text.Encoding]::GetEncoding(28591))).ReadToEnd()
      $stream.Close()
      [regex]::Matches($text, '"seenVersion":(null|"[^"]*")') | ForEach-Object { $_.Groups[1].Value }
    })
"localStorage hyprlayer:release-notes seenVersion: $(if ($values) { "$($values[-1]) (writes in order: $($values -join ' '))" } else { 'not stored' })"
$native = "$env:APPDATA\ai.brightblock.hyprlayer\native-release-notes.json"
"native-release-notes.json: $(if (Test-Path $native) { (Get-Content $native -Raw).Trim() } else { 'absent' })"
