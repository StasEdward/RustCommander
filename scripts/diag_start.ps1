# Starts the m4 build with stderr captured (panic messages) and a temp-folder INI
# (backs up and restores the real one), then closes it.
param([string]$Mode = 'dark', [switch]$NoRedirect)
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-diag'
New-Item -ItemType Directory "$t\p\sub1", "$t\q" -Force | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'b' | Set-Content "$t\p\sub1\b.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=$Mode
UndocumentedDarkMode=1

[LeftTabs]
Count=1
Active=0
Tab0=$t\p\sub1

[RightTabs]
Count=1
Active=0
Tab0=$t\q
"@ | Set-Content $ini
$err = Join-Path $env:TEMP 'sc-diag-err.txt'
$env:RUST_BACKTRACE = '1'
if ($NoRedirect) { $p = Start-Process $exe -PassThru } else { $p = Start-Process $exe -PassThru -RedirectStandardError $err }
Add-Type -Namespace D -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr SendMessageTimeoutW(IntPtr h, uint m, IntPtr w, IntPtr l, uint f, uint t, out IntPtr r);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
'@
for ($i = 0; $i -lt 16; $i++) {
  Start-Sleep -Milliseconds 500; $p.Refresh()
  if ($p.HasExited) { "t=$($i*500) exited code $($p.ExitCode)"; break }
  $l = [D.U]::FindWindowExW($p.MainWindowHandle, [IntPtr]::Zero, 'SysListView32', [NullString]::Value)
  $res = [IntPtr]::Zero
  $ok = [D.U]::SendMessageTimeoutW($l, 0x1004, [IntPtr]0, [IntPtr]0, 2, 400, [ref]$res)
  "t=$($i*500) main $($p.MainWindowHandle) responding $($p.Responding) rows $res ok $ok threads $($p.Threads.Count) cpu $($p.TotalProcessorTime.TotalMilliseconds)"
}
"mode $Mode alive: $(-not $p.HasExited) code: $($p.ExitCode)"
if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
Get-Content $err -ErrorAction SilentlyContinue | Select-Object -First 30
Remove-Item $err -ErrorAction SilentlyContinue
if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
