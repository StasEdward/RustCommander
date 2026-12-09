# Archive smoke test: Enter on a zip opens it as a folder, a folder inside it and back with
# "..", ".." from the archive root returns to its folder with the cursor on the zip, F3 views
# a file from it, F5 extracts to the other panel, F8 asks and Cancel keeps the zip, and the temp
# folder of the run is removed at exit. Uses target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class AU {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
 public static string Text(IntPtr h) { var s = new StringBuilder(1024); GetWindowTextW(h, s, 1024); return s.ToString(); }
 // Visible top-level windows of a process, with "class|title".
 public static List<KeyValuePair<IntPtr, string>> Windows(uint pid) {
  var l = new List<KeyValuePair<IntPtr, string>>();
  EnumWindows((h, x) => {
   uint p; GetWindowThreadProcessId(h, out p);
   if (p == pid && IsWindowVisible(h)) { var c = new StringBuilder(64); GetClassNameW(h, c, 64); l.Add(new KeyValuePair<IntPtr, string>(h, c + "|" + Text(h))); }
   return true;
  }, IntPtr.Zero);
  return l;
 }
}
'@

$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-arc'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\pack\sub", "$t\src", "$t\d1" | Out-Null
[IO.File]::WriteAllText("$t\pack\sub\a.txt", 'aaa')
[IO.File]::WriteAllText("$t\pack\b.txt", 'bbb')
[IO.Compression.ZipFile]::CreateFromDirectory("$t\pack", "$t\src\test.zip")
$zipLen = (Get-Item "$t\src\test.zip").Length
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`nUndocumentedDarkMode=1`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d1`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][AU]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function Rows($list) { [int][AU]::SendMessageW($list, 0x1004, [IntPtr]0, [IntPtr]0) }          # LVM_GETITEMCOUNT
function Cursor($list) { [int][AU]::SendMessageW($list, 0x100C, [IntPtr](-1), [IntPtr]1) }     # LVM_GETNEXTITEM, LVNI_FOCUSED
function Key($list, $vk) { Post $list 0x100 $vk 0 }
function GoRow($list, $row) { Key $list 0x24; for ($i = 0; $i -lt $row; $i++) { Key $list 0x28 }; Start-Sleep -Milliseconds 200 }
function WaitRows($list, $n, $ms = 5000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if ((Rows $list) -eq $n) { Start-Sleep -Milliseconds 150; return $true }; Start-Sleep -Milliseconds 30 }
  $false
}
function FindWindow($p, $pattern, $ms = 5000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [AU]::Windows([uint32]$p.Id)) { if ($w.Value -like $pattern) { return $w.Key } }
    Start-Sleep -Milliseconds 30
  }
  [IntPtr]::Zero
}
function WaitFile($path, $ms = 10000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if (Test-Path $path) { Start-Sleep -Milliseconds 200; return $true }; Start-Sleep -Milliseconds 50 }
  $false
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $list = [AU]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  [void][AU]::SetForegroundWindow($main)
  Check (WaitRows $list 2) "start: .. and test.zip (rows $(Rows $list))"

  # Enter on the zip: its root as a folder (.., sub, b.txt).
  GoRow $list 1; Key $list 0x0D
  Check (WaitRows $list 3) "Enter on test.zip lists it (rows $(Rows $list), expect 3)"
  # Into sub and back with "..".
  GoRow $list 1; Key $list 0x0D
  Check (WaitRows $list 2) "sub inside the zip (rows $(Rows $list), expect 2: .. a.txt)"
  GoRow $list 0; Key $list 0x0D
  Check (WaitRows $list 3) ".. back to the zip root (rows $(Rows $list))"
  # ".." from the archive root: its folder, cursor on the zip.
  GoRow $list 0; Key $list 0x0D
  Check (WaitRows $list 2) ".. from the archive root returns to src (rows $(Rows $list))"
  Start-Sleep -Milliseconds 300
  Check ((Cursor $list) -eq 1) "cursor on test.zip after leaving it (row $(Cursor $list))"

  # F3 on b.txt inside the zip: extracted to temp and shown in the viewer.
  GoRow $list 1; Key $list 0x0D
  [void](WaitRows $list 3)
  GoRow $list 2; Key $list 0x72
  $viewer = FindWindow $p '*b.txt*Viewer*'
  Check ($viewer -ne [IntPtr]::Zero) "F3 opens the viewer on b.txt from the zip"
  $tempRun = Join-Path $env:TEMP "RustCommander\$($p.Id)"
  Check (Test-Path $tempRun) "temp folder of this run exists while it runs"
  if ($viewer -ne [IntPtr]::Zero) { Post $viewer 0x100 0x1B 0; Start-Sleep -Milliseconds 400 }

  # F5 on b.txt: the F5 dialog, Enter, extracted into the other panel's folder.
  [void][AU]::SetForegroundWindow($main)
  GoRow $list 2; Key $list 0x74
  $dlg = FindWindow $p '#32770|Copy'
  Check ($dlg -ne [IntPtr]::Zero) "F5 inside the zip opens the Copy dialog"
  if ($dlg -ne [IntPtr]::Zero) {
    $combo = [AU]::FindWindowExW($dlg, [IntPtr]::Zero, 'ComboBox', $null)
    $edit = [AU]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $null)
    Post $edit 0x100 0x0D 0
    Check (WaitFile "$t\d1\b.txt") "F5 extracted b.txt to the other panel"
    Check ((Test-Path "$t\d1\b.txt") -and ([IO.File]::ReadAllText("$t\d1\b.txt") -eq 'bbb')) "extracted bytes are right"
  }

  # F8 inside the zip: asks to delete from the archive; Cancel leaves the zip as it was.
  Start-Sleep -Milliseconds 500
  [void][AU]::SetForegroundWindow($main)
  GoRow $list 2; Key $list 0x77
  $box = FindWindow $p '#32770|Delete'
  Check ($box -ne [IntPtr]::Zero) "F8 inside the zip asks for confirmation"
  if ($box -ne [IntPtr]::Zero) { Post $box 0x111 2 ([AU]::GetDlgItem($box, 2)); Start-Sleep -Milliseconds 800 }
  Check ((Get-Item "$t\src\test.zip").Length -eq $zipLen) "Cancel: the zip is unchanged"
  Check ((Rows $list) -eq 3) "the zip still lists 3 rows"

  # Exit: the run's temp folder goes away.
  Post $main 0x10 0 0
  [void]$p.WaitForExit(10000)
  Check $p.HasExited "app exited"
  Start-Sleep -Milliseconds 300
  Check (-not (Test-Path $tempRun)) "temp folder of the run removed at exit"
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_archive: all passed' } else { "smoke_archive: $($script:fails) FAILED" }
