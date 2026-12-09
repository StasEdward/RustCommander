# Writing into zips: with a zip open in the left panel, F5 from the right panel adds a file,
# F7 makes a folder, Shift+F6 renames, F8 deletes (confirmed), F6 moves a file out, and F4
# with an editor that changes the file and exits saves it back after "Update ...?" Yes.
# After each step the archive opens with .NET ZipFile and no *.rc-tmp-* file is left.
# Uses target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class ZW {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, string l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
 [DllImport("user32.dll")] static extern bool GetKeyboardState(byte[] s);
 [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] s);
 [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
 public static string Text(IntPtr h) { var s = new StringBuilder(1024); GetWindowTextW(h, s, 1024); return s.ToString(); }
 public static string Class(IntPtr h) { var c = new StringBuilder(64); GetClassNameW(h, c, 64); return c.ToString(); }
 public static List<KeyValuePair<IntPtr, string>> Windows(uint pid) {
  var l = new List<KeyValuePair<IntPtr, string>>();
  EnumWindows((h, x) => {
   uint p; GetWindowThreadProcessId(h, out p);
   if (p == pid && IsWindowVisible(h)) l.Add(new KeyValuePair<IntPtr, string>(h, Class(h) + "|" + Text(h)));
   return true;
  }, IntPtr.Zero);
  return l;
 }
 // All text of a dialog's static controls (a message box's message).
 public static string DialogText(IntPtr dlg) {
  var sb = new StringBuilder();
  EnumChildWindows(dlg, (h, x) => { if (Class(h) == "Static") sb.Append(Text(h)).Append('\n'); return true; }, IntPtr.Zero);
  return sb.ToString();
 }
 public static IntPtr FindChild(IntPtr parent, string cls) {
  IntPtr found = IntPtr.Zero;
  EnumChildWindows(parent, (h, x) => { if (IsWindowVisible(h) && Class(h) == cls) { found = h; return false; } return true; }, IntPtr.Zero);
  return found;
 }
 // Posts a key to `target` with Shift held in the key state its thread sees.
 public static void ShiftKey(IntPtr target, int vk) {
  uint pid; uint tid = GetWindowThreadProcessId(target, out pid); uint me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  var s = new byte[256]; GetKeyboardState(s); s[0x10] = 0x80; s[0xA0] = 0x80; SetKeyboardState(s);
  PostMessageW(target, 0x100, (IntPtr)vk, IntPtr.Zero);
  System.Threading.Thread.Sleep(400);
  s[0x10] = 0; s[0xA0] = 0; SetKeyboardState(s);
  AttachThreadInput(me, tid, false);
 }
}
'@

$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-zipw'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\pack\sub", "$t\src", "$t\d1", "$t\tools" | Out-Null
[IO.File]::WriteAllText("$t\pack\sub\a.txt", 'aaa')
[IO.File]::WriteAllText("$t\pack\b.txt", 'bbb')
[IO.File]::WriteAllText("$t\pack\c.txt", 'ccc')
[IO.Compression.ZipFile]::CreateFromDirectory("$t\pack", "$t\src\test.zip")
$zip = "$t\src\test.zip"
[IO.File]::WriteAllText("$t\d1\new.txt", 'new')
# The F4 "editor": appends a line to the file it is given and exits.
[IO.File]::WriteAllText("$t\tools\ed.cmd", "@echo edited>>%1`r`n")
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`nUndocumentedDarkMode=1`r`n`r`n[Tools]`r`nEditor=$t\tools\ed.cmd`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d1`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][ZW]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function Rows($list) { [int][ZW]::SendMessageW($list, 0x1004, [IntPtr]0, [IntPtr]0) }
function Key($list, $vk) { Post $list 0x100 $vk 0 }
function GoRow($list, $row) { Key $list 0x24; for ($i = 0; $i -lt $row; $i++) { Key $list 0x28 }; Start-Sleep -Milliseconds 200 }
function WaitRows($list, $n, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if ((Rows $list) -eq $n) { Start-Sleep -Milliseconds 150; return $true }; Start-Sleep -Milliseconds 30 }
  $false
}
function FindWindow($p, $pattern, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [ZW]::Windows([uint32]$p.Id)) { if ($w.Value -like $pattern) { return $w.Key } }
    Start-Sleep -Milliseconds 30
  }
  [IntPtr]::Zero
}
# A message box of the app whose message matches.
function FindBox($p, $title, $textPattern, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [ZW]::Windows([uint32]$p.Id)) {
      if ($w.Value -eq "#32770|$title" -and [ZW]::DialogText($w.Key) -like $textPattern) { return $w.Key }
    }
    Start-Sleep -Milliseconds 50
  }
  [IntPtr]::Zero
}
function Press($dlg, $id) { Post $dlg 0x111 $id ([ZW]::GetDlgItem($dlg, $id)) }
# Entry names of the zip (forward slashes), or $null when it does not open.
function Entries() {
  try { $z = [IO.Compression.ZipFile]::OpenRead($zip); try { @($z.Entries | ForEach-Object FullName) } finally { $z.Dispose() } }
  catch { $null }
}
function EntryText($name) {
  $z = [IO.Compression.ZipFile]::OpenRead($zip)
  try { $e = $z.GetEntry($name); if (-not $e) { return $null }; $r = New-Object IO.StreamReader($e.Open()); try { $r.ReadToEnd() } finally { $r.Dispose() } }
  finally { $z.Dispose() }
}
function WaitZip($cond, $ms = 10000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { $e = Entries; if ($e -ne $null -and (& $cond $e)) { Start-Sleep -Milliseconds 200; return $true }; Start-Sleep -Milliseconds 100 }
  $false
}
function Clean($what) {
  Check ((Entries) -ne $null) "$what`: the zip opens"
  Check (@(Get-ChildItem $t\src -Filter '*.rc-tmp-*' -Force).Count -eq 0) "$what`: no temp file left"
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $l1 = [ZW]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  $l2 = [ZW]::FindWindowExW($main, $l1, 'SysListView32', $null)
  Check ((WaitRows $l1 2) -and (WaitRows $l2 2)) "start: left .. test.zip, right .. new.txt"

  # Into the zip: .. sub b.txt c.txt
  GoRow $l1 1; Key $l1 0x0D
  Check (WaitRows $l1 4) "Enter on test.zip lists it (rows $(Rows $l1), expect 4)"

  # F5 in the right panel: new.txt into the zip.
  GoRow $l2 1; Key $l2 0x74
  $dlg = FindWindow $p '#32770|Copy'
  Check ($dlg -ne [IntPtr]::Zero) "F5 opens the Copy dialog"
  if ($dlg -ne [IntPtr]::Zero) { Press $dlg 1 }
  Check (WaitZip { param($e) $e -contains 'new.txt' }) "F5: new.txt is in the zip"
  Check (WaitRows $l1 5) "F5: the zip panel lists new.txt (rows $(Rows $l1), expect 5)"
  Clean 'F5'

  # F7 in the zip: NewDir.
  Key $l1 0x76
  $dlg = FindWindow $p '#32770|New folder'
  Check ($dlg -ne [IntPtr]::Zero) "F7 opens the New folder dialog"
  if ($dlg -ne [IntPtr]::Zero) {
    [void][ZW]::SendMessageW([ZW]::GetDlgItem($dlg, 100), 0x000C, [IntPtr]0, 'NewDir')
    Press $dlg 1
  }
  Check (WaitZip { param($e) $e -contains 'NewDir/' }) "F7: NewDir/ is in the zip"
  Check (WaitRows $l1 6) "F7: rows $(Rows $l1), expect 6 (.. NewDir sub b c new)"
  Clean 'F7'

  # Shift+F6 on c.txt (row 4): renamed.txt.
  GoRow $l1 4
  [ZW]::ShiftKey($l1, 0x75)
  $edit = [ZW]::FindChild($main, 'Edit')
  Check ($edit -ne [IntPtr]::Zero) "Shift+F6 opens the rename edit"
  if ($edit -ne [IntPtr]::Zero) {
    [void][ZW]::SendMessageW($edit, 0x000C, [IntPtr]0, 'renamed.txt')
    Post $edit 0x100 0x0D 0
  }
  Check (WaitZip { param($e) ($e -contains 'renamed.txt') -and -not ($e -contains 'c.txt') }) "Shift+F6: c.txt is renamed.txt in the zip"
  Check ((EntryText 'renamed.txt') -eq 'ccc') "Shift+F6: the renamed entry keeps its bytes"
  Clean 'Shift+F6'

  # F8 on b.txt (row 3: .. NewDir sub b.txt new.txt renamed.txt), confirmed.
  [void](WaitRows $l1 6)
  GoRow $l1 3; Key $l1 0x77
  $box = FindBox $p 'Delete' '*Delete*b.txt*'
  Check ($box -ne [IntPtr]::Zero) "F8 asks to delete b.txt from the archive"
  if ($box -ne [IntPtr]::Zero) { Press $box 1 }
  Check (WaitZip { param($e) -not ($e -contains 'b.txt') }) "F8: b.txt is gone from the zip"
  Check (WaitRows $l1 5) "F8: rows $(Rows $l1), expect 5"
  Clean 'F8'

  # F6 renamed.txt (row 4: .. NewDir sub new.txt renamed.txt) out to the right panel.
  GoRow $l1 4; Key $l1 0x75
  $dlg = FindWindow $p '#32770|Move'
  Check ($dlg -ne [IntPtr]::Zero) "F6 opens the Move dialog"
  if ($dlg -ne [IntPtr]::Zero) { Press $dlg 1 }
  Check (WaitZip { param($e) -not ($e -contains 'renamed.txt') }) "F6: renamed.txt is gone from the zip"
  Check ((Test-Path "$t\d1\renamed.txt") -and ([IO.File]::ReadAllText("$t\d1\renamed.txt") -eq 'ccc')) "F6: renamed.txt is on disk with its bytes"
  Clean 'F6'

  # F4 on new.txt (row 3): the editor appends a line and exits; Yes saves it back.
  [void](WaitRows $l1 4)
  GoRow $l1 3; Key $l1 0x73
  $box = FindBox $p 'Rust Commander' '*Update new.txt in test.zip?*' 15000
  Check ($box -ne [IntPtr]::Zero) "F4: after the editor, 'Update new.txt in test.zip?'"
  if ($box -ne [IntPtr]::Zero) { Press $box 6 }
  $saved = $false
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while (-not $saved -and $sw.ElapsedMilliseconds -lt 10000) {
    try { $saved = (EntryText 'new.txt') -like 'new*edited*' } catch { }
    if (-not $saved) { Start-Sleep -Milliseconds 100 }
  }
  Check $saved "F4: new.txt in the zip has the edit"
  Clean 'F4'

  # Exit: nothing is pending, so no question.
  Post $main 0x10 0 0
  [void]$p.WaitForExit(10000)
  Check $p.HasExited "app exited without asking"
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_zipwrite: all passed' } else { "smoke_zipwrite: $($script:fails) FAILED" }
