# Debug build + crash backtrace (temporary diagnostics). Temp-folder INI; real INI restored.
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
cargo build --target-dir target\m4 2>&1 | Select-String 'error|Finished'
$exe = "$root\target\m4\debug\RustCommander.exe"
$ini = "$root\target\m4\debug\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-diag'
New-Item -ItemType Directory "$t\p\sub1", "$t\q" -Force | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'b' | Set-Content "$t\p\sub1\b.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
"[Theme]`r`nMode=dark`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\p\sub1`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\q" | Set-Content $ini
$log = Join-Path $env:TEMP 'sc-crash.txt'
Remove-Item $log -ErrorAction SilentlyContinue
$env:SC_CRASH_LOG = $log
$p = Start-Process $exe -PassThru
Start-Sleep 6; $p.Refresh()
"alive: $(-not $p.HasExited) code $($p.ExitCode)"
if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
if (Test-Path $log) { Get-Content $log | Select-String -NotMatch '^\s+at ' | Select-Object -First 60 }
if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
