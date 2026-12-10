# Viewer position smoke test: a viewer opens where the last one was, also maximized, after a
# restart, and with the place saved on a monitor that is gone. Uses target\m4\release; files
# only in %TEMP%\sc-smoke-vplace.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-vplace'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
'hello' | Set-Content "$t\p\a.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[LeftTabs]
Count=1
Active=0
Tab0=$t\p
Tab0Cursor=a.txt

[RightTabs]
Count=1
Active=0
Tab0=$t\q
"@ | Set-Content $ini -Encoding utf8

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr c);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int t, bool r);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
public struct RECT { public int L, T, R, B; }
'@
[void][W.U]::SetProcessDpiAwarenessContext([IntPtr](-4))
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -ceq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Viewer() { [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, 'RustCommander.Viewer', $N) }
function Place($h) { $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($h, [ref]$r); "$($r.L) $($r.T) $($r.R - $r.L) $($r.B - $r.T)" }
function View() {
  [void][W.U]::PostMessageW($script:list, 0x100, [IntPtr]0x72, [IntPtr]0)
  for ($i = 0; $i -lt 40 -and (Viewer) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100 }
  Start-Sleep -Milliseconds 400; Viewer
}
function Shut($h) { [void][W.U]::PostMessageW($h, 0x10, [IntPtr]0, [IntPtr]0); Start-Sleep -Milliseconds 500 }
function Launch() {
  $script:p = Start-Process $exe -PassThru; Start-Sleep 2; $script:p.Refresh(); $script:main = $script:p.MainWindowHandle
  $script:list = [W.U]::FindWindowExW($script:main, [IntPtr]::Zero, 'SysListView32', $N)
}
# The program ends as its user ends it, so that it saves its settings.
function Quit() { Shut $script:main; [void]$script:p.WaitForExit(5000) }

try {
  if ((Viewer) -ne [IntPtr]::Zero) { throw 'a viewer is open already: close it, then run again' }
  Launch
  $v = View; [void][W.U]::MoveWindow($v, 140, 90, 720, 480, $true); Start-Sleep -Milliseconds 300
  Shut $v; $v = View
  Check 'the next viewer opens there' (Place $v) '140 90 720 480'
  [void][W.U]::MoveWindow($v, 200, 120, 640, 400, $true); Start-Sleep -Milliseconds 300
  Quit   # with the viewer open
  Check 'the program ended' $script:p.HasExited 'True'
  Launch; $v = View
  Check 'after a restart too' (Place $v) '200 120 640 400'
  [void][W.U]::ShowWindow($v, 3); Start-Sleep -Milliseconds 500
  Shut $v; $v = View
  Check 'maximized' ([W.U]::IsZoomed($v)) 'True'
  [void][W.U]::ShowWindow($v, 9); Start-Sleep -Milliseconds 500
  Check 'and back to its place' "$(Place $v) $([W.U]::IsZoomed($v))" '200 120 640 400 False'
  [void][W.U]::ShowWindow($v, 6); Start-Sleep -Milliseconds 500
  Shut $v; $v = View
  Check 'a minimized one left its place as it was' (Place $v) '200 120 640 400'
  Quit
  $text = (Get-Content $ini -Raw -Encoding utf8) -replace '(?s)\[Viewer\].*?(?=\r?\n\[|\z)', "[Viewer]`r`nLeft=-90000`r`nTop=-90000`r`nRight=-89300`r`nBottom=-89500`r`nMaximized=0`r`n"
  [IO.File]::WriteAllText($ini, $text)
  Launch; $v = View
  $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($v, [ref]$r)
  Check 'a place off the screen is brought back' "$($r.L -gt -10000) $($r.R - $r.L) $($r.B - $r.T)" 'True 700 500'
} finally {
  if ($script:p -and -not $script:p.HasExited) { [void]$script:p.CloseMainWindow(); if (-not $script:p.WaitForExit(4000)) { $script:p.Kill() } }
  Start-Sleep -Milliseconds 300
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
