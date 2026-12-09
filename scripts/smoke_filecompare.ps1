# File compare: Ctrl+Shift+F3 with the cursor on a file in the left panel and on ".." in
# the right one compares it with the file of the same name; the window title gives the
# result (text differences, identical files, binary files by offset); Esc closes it.
# Uses target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class FC {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
 [DllImport("user32.dll")] static extern bool GetKeyboardState(byte[] s);
 [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] s);
 [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
 static string Text(IntPtr h) { var s = new StringBuilder(1024); GetWindowTextW(h, s, 1024); return s.ToString(); }
 static string Class(IntPtr h) { var c = new StringBuilder(64); GetClassNameW(h, c, 64); return c.ToString(); }
 public static List<KeyValuePair<IntPtr, string>> Windows(uint pid) {
  var l = new List<KeyValuePair<IntPtr, string>>();
  EnumWindows((h, x) => { uint p; GetWindowThreadProcessId(h, out p);
   if (p == pid && IsWindowVisible(h)) l.Add(new KeyValuePair<IntPtr, string>(h, Class(h) + "|" + Text(h))); return true; }, IntPtr.Zero);
  return l;
 }
 public static void CtrlShiftKey(IntPtr target, int vk) {
  uint pid; uint tid = GetWindowThreadProcessId(target, out pid); uint me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  var s = new byte[256]; GetKeyboardState(s);
  s[0x11] = 0x80; s[0xA2] = 0x80; s[0x10] = 0x80; s[0xA0] = 0x80; SetKeyboardState(s);
  PostMessageW(target, 0x100, (IntPtr)vk, IntPtr.Zero);
  System.Threading.Thread.Sleep(400);
  s[0x11] = 0; s[0xA2] = 0; s[0x10] = 0; s[0xA0] = 0; SetKeyboardState(s);
  AttachThreadInput(me, tid, false);
 }
}
'@

$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-filecompare'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\A", "$t\B" | Out-Null
[IO.File]::WriteAllText("$t\A\t.txt", "one`ntwo`nthree`nfour`nfive`n")
[IO.File]::WriteAllText("$t\B\t.txt", "one`nTWO`nthree`nfour`nfive`nsix`n")
[IO.File]::WriteAllText("$t\A\same.txt", "identical`r`n")
[IO.File]::WriteAllText("$t\B\same.txt", "identical`r`n")
$bin = New-Object byte[] 256; for ($i = 0; $i -lt 256; $i++) { $bin[$i] = [byte]$i }
[IO.File]::WriteAllBytes("$t\A\bin.dat", $bin)
$bin[100] = 0xEE
[IO.File]::WriteAllBytes("$t\B\bin.dat", $bin)
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\A`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\B`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Key($list, $vk) { [void][FC]::PostMessageW($list, 0x100, [IntPtr]$vk, [IntPtr]0) }
function GoRow($list, $row) { Key $list 0x24; for ($i = 0; $i -lt $row; $i++) { Key $list 0x28 }; Start-Sleep -Milliseconds 250 }
function FindCompare($p, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    # The window opens at once and says "comparing..." until the worker is done.
    foreach ($w in [FC]::Windows([uint32]$p.Id)) {
      if ($w.Value -like 'RustCommander.Compare|*' -and $w.Value -notlike '*(comparing...)') { return $w }
    }
    Start-Sleep -Milliseconds 50
  }
  $null
}
function Gone($h, $p, $ms = 3000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    if (-not ([FC]::Windows([uint32]$p.Id) | Where-Object { $_.Key -eq $h })) { return $true }
    Start-Sleep -Milliseconds 50
  }
  $false
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $l1 = [FC]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  $l2 = [FC]::FindWindowExW($main, $l1, 'SysListView32', $null)
  GoRow $l2 0   # right panel cursor on "..": the same name is used

  # Rows: .. bin.dat same.txt t.txt
  foreach ($case in @(@(3, '*t.txt <-> t.txt - Compare (2 differences)'),
                      @(2, '*same.txt <-> same.txt - Compare (files are identical)'),
                      @(1, '*bin.dat <-> bin.dat - Compare (files differ from offset 0x64)'))) {
    GoRow $l1 $case[0]
    [FC]::CtrlShiftKey($l1, 0x72)
    $w = FindCompare $p
    Check ($w -and $w.Value -like $case[1]) "Ctrl+Shift+F3 row $($case[0]): $($w.Value)"
    if ($w) {
      Key $w.Key 0x4E   # N: next difference, must not crash
      Key $w.Key 0x48   # H: text/hex
      Key $w.Key 0x1B   # Esc
      Check (Gone $w.Key $p) "Esc closes the compare window"
    }
  }
  $p.Refresh(); Check (-not $p.HasExited) "app alive"
  [void]$p.CloseMainWindow(); [void]$p.WaitForExit(5000)
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_filecompare: all passed' } else { "smoke_filecompare: $($script:fails) FAILED" }
