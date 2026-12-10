# In-place rename by clicking: the first click on a file only selects it, even when the
# cursor is on it already; a second, later click starts the rename, after a pause. Uses
# target\m4\release; files only in %TEMP%\sc-smoke-click. The window must be able to take
# the focus.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-click'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'b' | Set-Content "$t\p\b.txt"; 'c' | Set-Content "$t\p\c.txt"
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

[ButtonBar]
Show=0
"@ | Set-Content $ini -Encoding utf8

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern uint GetDoubleClickTime();
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
[DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint tid, ref GUI g);
public struct GUI { public int cb, flags; public IntPtr active, focus, capture, menu, move, caret; public int l, t, r, b; }
public static IntPtr Focus(IntPtr h) { GUI g = new GUI(); g.cb = System.Runtime.InteropServices.Marshal.SizeOf(typeof(GUI)); GetGUIThreadInfo(GetWindowThreadProcessId(h, IntPtr.Zero), ref g); return g.focus; }
'@
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
# The rename box is an edit child of the main window (the command line's is in its combo).
function Renaming() { [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'Edit', $N) -ne [IntPtr]::Zero }
function Cursor() { [int][W.U]::SendMessageW($l1, 0x100C, [IntPtr](-1), [IntPtr]1) }
function Key($vk) { [void][W.U]::PostMessageW($l1, 0x100, [IntPtr]$vk, [IntPtr]0); Start-Sleep -Milliseconds 200 }
# A click on the name in row $row (0 is ..), 24 pixels of header above.
function Click($row) {
  $y = [int]((24 + 19 * $row + 9) * $dpi / 96); $x = [int](40 * $dpi / 96)
  $lp = [IntPtr](($y -shl 16) -bor $x)
  [void][W.U]::PostMessageW($l1, 0x201, [IntPtr]1, $lp); [void][W.U]::PostMessageW($l1, 0x202, [IntPtr]0, $lp)
}
$dbl = [W.U]::GetDoubleClickTime()
function Long() { Start-Sleep -Milliseconds (3 * $dbl) }

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $dpi = [W.U]::GetDpiForWindow($main)
  if ([W.U]::Focus($main) -ne $l1) { throw 'the list has no focus: start this with the desktop free' }
  Check 'the cursor starts on a.txt' (Cursor) 1

  Click 1; Long
  Check 'one click on the cursor row only selects' (Renaming) 'False'
  Click 1; Start-Sleep -Milliseconds ([int]($dbl * 1.4))
  Check 'the second click waits' (Renaming) 'False'
  Long
  Check 'then starts the rename' (Renaming) 'True'
  Key 0x1B; $e = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'Edit', $N)
  [void][W.U]::PostMessageW($e, 0x100, [IntPtr]0x1B, [IntPtr]0); Start-Sleep -Milliseconds 400
  Check 'Esc ends it' (Renaming) 'False'

  Click 2; Long
  Check 'a click on another row selects it' "$(Cursor) $(Renaming)" '2 False'
  Click 2; Key 0x28; Long
  Check 'a key during the wait calls it off' "$(Cursor) $(Renaming)" '3 False'
  Click 3; Long
  Check 'a click after moving by key only selects' (Renaming) 'False'
  Click 3; Long
  Check 'and the next one renames' (Renaming) 'True'
  Key 0x1B; $e = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'Edit', $N); [void][W.U]::PostMessageW($e, 0x100, [IntPtr]0x1B, [IntPtr]0); Start-Sleep -Milliseconds 400
  Click 1; Start-Sleep -Milliseconds ($dbl * 1.3); Click 1; Start-Sleep -Milliseconds 100; Click 2; Start-Sleep -Milliseconds 100; Click 1; Long
  Check 'a click on another file meanwhile calls it off' (Renaming) 'False'
  Check 'still running' $p.HasExited 'False'
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
