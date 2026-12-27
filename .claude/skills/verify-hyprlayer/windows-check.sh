#!/usr/bin/env bash
# Static checks for windows/ on a Mac: hlwin.cs as C# 5 against .NET Framework 4.8 (the box's csc), every .ps1 against
# Windows PowerShell 5.1 syntax, ASCII only (5.1 reads a BOM-less file as ANSI), wrun.sh's helpers, and rpc.cjs's syntax.
# Needs dotnet, pwsh and node. PSScriptAnalyzer is used from PSMODULEPATH or saved into $T on first run.
set -euo pipefail
D=$(cd "$(dirname "$0")/windows" && pwd); T=${T:-$(mktemp -d)}; fail=0
step() { printf '== %s\n' "$*"; }

step "hlwin.cs: C# 5, net48, winexe"
cat > "$T/hlwin.csproj" <<XML
<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>WinExe</OutputType><TargetFramework>net48</TargetFramework>
<LangVersion>5</LangVersion><ImplicitUsings>disable</ImplicitUsings><Nullable>disable</Nullable><TreatWarningsAsErrors>true</TreatWarningsAsErrors>
<EnableDefaultCompileItems>false</EnableDefaultCompileItems></PropertyGroup><ItemGroup><Compile Include="$D/hlwin.cs" /></ItemGroup></Project>
XML
rm -rf "$T/out"
dotnet build "$T/hlwin.csproj" -nologo -v q -o "$T/out" > "$T/build.log" 2>&1 && [ -f "$T/out/hlwin.exe" ] && echo "built hlwin.exe" ||
  { grep -E 'error|Error\(s\)' "$T/build.log" | sort -u; fail=1; }

step "ps1: ASCII, parse, PSScriptAnalyzer (5.1 syntax)"
perl -ne 'if (/[^\x00-\x7F]/) { print "NON-ASCII $ARGV:$.\n"; $bad = 1 } close ARGV if eof; END { exit $bad }' "$D"/*.ps1 || fail=1
mkdir -p "$T/psmod"
pwsh -NoProfile -File /dev/stdin "$D" "$T" <<'PS' || fail=1
param($D, $T)
if (-not (Get-Module -ListAvailable PSScriptAnalyzer)) { if (-not (Test-Path "$T/psmod/PSScriptAnalyzer")) { Save-Module PSScriptAnalyzer -Path "$T/psmod" -Repository PSGallery }; $env:PSModulePath = "$T/psmod" + [IO.Path]::PathSeparator + $env:PSModulePath }
$bad = 0
$settings = @{ Rules = @{ PSUseCompatibleSyntax = @{ Enable = $true; TargetVersions = @('5.1') } } }
foreach ($f in Get-ChildItem "$D/*.ps1") {
  $errs = $null; [void][Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$null, [ref]$errs)
  $errs | % { "PARSE $($f.Name):$($_.Extent.StartLineNumber) $($_.Message)"; $bad++ }
  Invoke-ScriptAnalyzer -Path $f.FullName -Settings $settings -Severity Error, Warning |
    ? { $_.RuleName -notin 'PSAvoidUsingCmdletAliases', 'PSReviewUnusedParameter', 'PSAvoidUsingWriteHost', 'PSAvoidUsingPositionalParameters', 'PSUseShouldProcessForStateChangingFunctions', 'PSUseApprovedVerbs', 'PSUseSingularNouns' } |
    % { "PSSA $($f.Name):$($_.Line) $($_.RuleName) $($_.Message)"; $bad++ }
}
"ps1 findings: $bad"; exit [int]($bad -gt 0)
PS

step "wrun.sh: syntax, USERPROFILE derivation, idle_ok"
bash -n "$D/wrun.sh" || fail=1
bash <<SH || fail=1
set -u; N=hl-verify W=$T HL_WINDOWS_HOST=windows-test-host
ssh() { printf 'C:\\\\Users\\\\someone\r\n'; }
source "$D/wrun.sh"
[ "\$B" = 'C:\\Users\\someone\\hl-verify' ] || { echo "B=\$B"; exit 1; }
s() { for i in 1 2 3 4 5 6; do echo "sample \$i idle_ms \${1:-600000} fg 15956 \${2:-explorer}"; done; }
case_() { local want=\$1; shift; FIX=("\$@"); wrun() { echo "2026-11-30T09:00:00 session 4 cmd idle"; "\${FIX[@]}"; echo "idle_ms 40 fg 15956 explorer"; }
  if idle_ok >/dev/null; then got=pass; else got=stop; fi; [ \$got = \$want ] && echo "ok \$want: \$*" || { echo "WRONG \$got: \$*"; return 1; }; }
r=0
case_ pass s || r=1
case_ stop s 3000 || r=1
case_ stop s 600000 Overwatch || r=1
case_ stop eval 's | head -5' || r=1
case_ stop eval 's; echo "sample 7 idle_ms 600000 fg 1 explorer"' || r=1
case_ stop eval 's | sed "3s/600000/119999/"' || r=1
exit \$r
SH
ssh() { printf 'garbage\r\n'; }; export -f ssh
( N=x W=$T HL_WINDOWS_HOST=windows-test-host; source "$D/wrun.sh" >/dev/null ) && { echo "WRONG: sourced with no USERPROFILE"; fail=1; } || echo "ok refuses a bad USERPROFILE"

step "credential files: named only in SKILL.md's rule 6, mtimes.ps1's metadata-only list and logins.ps1's name list"
S=$(dirname "$D")/SKILL.md; C='\.credentials\\?\.json|auth\\?\.json'
grep -rnE "$C" "$D" "$S" | grep -vE "^$S:[0-9]+:6\. \*\*Never touch the user's credential files|^$D/mtimes\.ps1:[0-9]+:\\\$metaOnly = |^$D/logins\.ps1:[0-9]+:\\\$names = " && { echo "a credential file is named outside rule 6"; fail=1; }
[ "$(grep -c "^6\. \*\*Never touch the user's credential files: claude's \`\.credentials\.json\`, codex's \`\.codex\\\\auth\.json\` and OpenCode's \`opencode\\\\auth\.json\`" "$S")" = 1 ] || { echo "rule 6 missing or changed"; fail=1; }
grep -qF 'if ($metaOnly -contains $p) { "metadata-only" }' "$D/mtimes.ps1" || { echo "mtimes.ps1 may hash a credential file"; fail=1; }
echo "credential check done"

step "rpc.cjs syntax"
node --check "$D/rpc.cjs" || fail=1

[ $fail = 0 ] && echo "ALL OK" || { echo "FAILED"; exit 1; }
