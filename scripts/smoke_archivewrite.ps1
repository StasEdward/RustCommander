# Writing into 7z and tar: with test.7z, then test.tar.gz, open in the left panel, F5 from the
# right panel adds a file, F7 makes a folder, Shift+F6 renames, F8 deletes (confirmed), F6 moves
# a file out, and F4 with an editor that changes the file and exits saves it back. After each
# step Windows' own tar opens the archive and no *.rc-tmp-* file is left. Then F5 into a 7z with
# encrypted files asks for the password and encrypts, and in a RAR F7 opens no dialog.
# Uses target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class AW {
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
$tar = "$env:SystemRoot\System32\tar.exe"
$data = "$root\crates\sc-core\tests\data"
$t = Join-Path $env:TEMP 'sc-smoke-arcw'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\pack\sub", "$t\src", "$t\d1", "$t\tools" | Out-Null
[IO.File]::WriteAllText("$t\pack\sub\a.txt", 'aaa')
[IO.File]::WriteAllText("$t\pack\b.txt", 'bbb')
[IO.File]::WriteAllText("$t\pack\c.txt", 'ccc')
& $tar -a -cf "$t\src\test.7z" -C "$t\pack" sub b.txt c.txt
& $tar -czf "$t\src\test.tar.gz" -C "$t\pack" sub b.txt c.txt
Copy-Item "$data\encrypted\encrypted_data.7z" "$t\src\enc.7z"
Copy-Item "$data\rar\stored.rar" "$t\src\stored.rar"
[IO.File]::WriteAllText("$t\d1\new.txt", 'new')
# The F4 "editor": appends a line to the file it is given and exits.
[IO.File]::WriteAllText("$t\tools\ed.cmd", "@echo edited>>%1`r`n")
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`nUndocumentedDarkMode=1`r`n`r`n[Tools]`r`nEditor=$t\tools\ed.cmd`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d1`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")
$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][AW]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function Rows($list) { [int][AW]::SendMessageW($list, 0x1004, [IntPtr]0, [IntPtr]0) }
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
    foreach ($w in [AW]::Windows([uint32]$p.Id)) { if ($w.Value -like $pattern) { return $w.Key } }
    Start-Sleep -Milliseconds 30
  }
  [IntPtr]::Zero
}
# A message box of the app whose message matches.
function FindBox($p, $title, $textPattern, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [AW]::Windows([uint32]$p.Id)) {
      if ($w.Value -eq "#32770|$title" -and [AW]::DialogText($w.Key) -like $textPattern) { return $w.Key }
    }
    Start-Sleep -Milliseconds 50
  }
  [IntPtr]::Zero
}
function Press($dlg, $id) { Post $dlg 0x111 $id ([AW]::GetDlgItem($dlg, $id)) }
# tar's output, or $null when it fails (its complaints go to a file, not to PowerShell).
function Tar($arguments) {
  $o = & cmd /c "`"$tar`" $arguments 2>`"$t\tar.err`""
  if ($LASTEXITCODE -eq 0) { , @($o) } else { $null }
}
function Entries() { Tar "-tf `"$arc`"" }
function EntryText($name) { $o = Tar "-xOf `"$arc`" $name"; if ($o -eq $null) { $null } else { $o -join "`n" } }
function WaitArc($cond, $ms = 10000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { $e = Entries; if ($e -ne $null -and (& $cond $e)) { Start-Sleep -Milliseconds 200; return $true }; Start-Sleep -Milliseconds 100 }
  $false
}
function Clean($what) {
  Check ((Entries) -ne $null) "$what`: tar opens the archive"
  Check (@(Get-ChildItem $t\src -Filter '*.rc-tmp-*' -Force).Count -eq 0) "$what`: no temp file left"
}
# F5 of new.txt (row 1 of the right panel); OK of the Copy dialog.
function CopyIn($what) {
  GoRow $l2 1; Key $l2 0x74
  $dlg = FindWindow $p '#32770|Copy'
  Check ($dlg -ne [IntPtr]::Zero) "$what`: F5 opens the Copy dialog"
  if ($dlg -ne [IntPtr]::Zero) { Press $dlg 1 }
}

# Every operation in the archive $name, which is on row $row of the left panel.
function Run($name, $row) {
  $script:arc = "$t\src\$name"
  GoRow $l1 $row; Key $l1 0x0D
  Check (WaitRows $l1 4) "$name`: Enter lists it (rows $(Rows $l1), expect 4)"

  CopyIn $name
  Check (WaitArc { param($e) $e -contains 'new.txt' }) "$name F5: new.txt is in the archive"
  Check (WaitRows $l1 5) "$name F5: the panel lists new.txt (rows $(Rows $l1), expect 5)"
  Clean "$name F5"

  Key $l1 0x76
  $dlg = FindWindow $p '#32770|New folder'
  Check ($dlg -ne [IntPtr]::Zero) "$name`: F7 opens the New folder dialog"
  if ($dlg -ne [IntPtr]::Zero) {
    [void][AW]::SendMessageW([AW]::GetDlgItem($dlg, 100), 0x000C, [IntPtr]0, 'NewDir')
    Press $dlg 1
  }
  Check (WaitArc { param($e) $e -contains 'NewDir/' }) "$name F7: NewDir/ is in the archive"
  Check (WaitRows $l1 6) "$name F7: rows $(Rows $l1), expect 6 (.. NewDir sub b c new)"
  Clean "$name F7"

  # F7 with the name of a file: refused, the file stays.
  Key $l1 0x76
  $dlg = FindWindow $p '#32770|New folder'
  if ($dlg -ne [IntPtr]::Zero) {
    [void][AW]::SendMessageW([AW]::GetDlgItem($dlg, 100), 0x000C, [IntPtr]0, 'B.TXT')
    Press $dlg 1
  }
  Start-Sleep -Milliseconds 1000
  Check ((EntryText 'b.txt') -eq 'bbb') "$name F7: a folder does not take the place of the file b.txt"
  Check ((Rows $l1) -eq 6) "$name F7: still 6 rows ($(Rows $l1))"

  GoRow $l1 4
  [AW]::ShiftKey($l1, 0x75)
  $edit = [AW]::FindChild($main, 'Edit')
  Check ($edit -ne [IntPtr]::Zero) "$name`: Shift+F6 opens the rename edit"
  if ($edit -ne [IntPtr]::Zero) {
    [void][AW]::SendMessageW($edit, 0x000C, [IntPtr]0, 'renamed.txt')
    Post $edit 0x100 0x0D 0
  }
  Check (WaitArc { param($e) ($e -contains 'renamed.txt') -and -not ($e -contains 'c.txt') }) "$name Shift+F6: c.txt is renamed.txt"
  Check ((EntryText 'renamed.txt') -eq 'ccc') "$name Shift+F6: the renamed entry keeps its bytes"
  Clean "$name Shift+F6"

  [void](WaitRows $l1 6)
  GoRow $l1 3; Key $l1 0x77
  $box = FindBox $p 'Delete' '*Delete*b.txt*'
  Check ($box -ne [IntPtr]::Zero) "$name`: F8 asks to delete b.txt"
  if ($box -ne [IntPtr]::Zero) { Press $box 1 }
  Check (WaitArc { param($e) -not ($e -contains 'b.txt') }) "$name F8: b.txt is gone"
  Check (WaitRows $l1 5) "$name F8: rows $(Rows $l1), expect 5"
  Check ((EntryText 'sub/a.txt') -eq 'aaa') "$name F8: sub/a.txt keeps its bytes"
  Clean "$name F8"

  GoRow $l1 4; Key $l1 0x75
  $dlg = FindWindow $p '#32770|Move'
  Check ($dlg -ne [IntPtr]::Zero) "$name`: F6 opens the Move dialog"
  if ($dlg -ne [IntPtr]::Zero) { Press $dlg 1 }
  Check (WaitArc { param($e) -not ($e -contains 'renamed.txt') }) "$name F6: renamed.txt is gone"
  Check ((Test-Path "$t\d1\renamed.txt") -and ([IO.File]::ReadAllText("$t\d1\renamed.txt") -eq 'ccc')) "$name F6: renamed.txt is on disk with its bytes"
  Clean "$name F6"

  [void](WaitRows $l1 4)
  GoRow $l1 3; Key $l1 0x73
  $box = FindBox $p 'Rust Commander' "*Update new.txt in $name`?*" 15000
  Check ($box -ne [IntPtr]::Zero) "$name F4: after the editor, 'Update new.txt in $name`?'"
  if ($box -ne [IntPtr]::Zero) { Press $box 6 }
  $saved = WaitArc { param($e) (EntryText 'new.txt') -like 'new*edited*' }
  Check $saved "$name F4: new.txt in the archive has the edit"
  Clean "$name F4"

  # Back to the folder, for the next archive.
  Remove-Item "$t\d1\renamed.txt" -ErrorAction SilentlyContinue
  [void](WaitRows $l2 2)
  GoRow $l1 0; Key $l1 0x0D
  Check (WaitRows $l1 5) "$name`: .. leaves it (rows $(Rows $l1), expect 5)"
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $l1 = [AW]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  $l2 = [AW]::FindWindowExW($main, $l1, 'SysListView32', $null)
  # .. enc.7z stored.rar test.7z test.tar.gz
  Check ((WaitRows $l1 5) -and (WaitRows $l2 2)) "start: left .. and four archives, right .. new.txt"
  Run 'test.7z' 3
  Run 'test.tar.gz' 4

  # A 7z with encrypted files and visible names.
  $script:arc = "$t\src\enc.7z"
  GoRow $l1 1; Key $l1 0x0D
  Check (WaitRows $l1 3) "enc.7z lists without a password (rows $(Rows $l1), expect 3)"
  CopyIn 'enc.7z'
  $pw = FindWindow $p '#32770|Password'
  Check ($pw -ne [IntPtr]::Zero) 'enc.7z: F5 asks for the password'
  if ($pw -ne [IntPtr]::Zero) {
    [void][AW]::SendMessageW([AW]::GetDlgItem($pw, 100), 0x000C, [IntPtr]0, 'secret')
    Press $pw 1
  }
  Check (WaitArc { param($e) $e -contains 'new.txt' }) 'enc.7z F5: new.txt is in the archive'
  Check ((EntryText 'new.txt') -eq $null) 'enc.7z F5: it cannot be read without the password'
  Clean 'enc.7z F5'
  [void](WaitRows $l1 4)
  GoRow $l1 0; Key $l1 0x0D; [void](WaitRows $l1 5)

  # RAR stays read-only.
  $before = (Get-FileHash "$t\src\stored.rar").Hash
  GoRow $l1 2; Key $l1 0x0D
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ((Rows $l1) -eq 5 -and $sw.ElapsedMilliseconds -lt 8000) { Start-Sleep -Milliseconds 50 }
  Start-Sleep -Milliseconds 300
  Key $l1 0x76
  $dlg = FindWindow $p '#32770|New folder' 1500
  Check ($dlg -eq [IntPtr]::Zero) 'RAR: F7 opens no dialog'
  Check ((Get-FileHash "$t\src\stored.rar").Hash -eq $before) 'RAR: the file is as it was'

  Post $main 0x10 0 0
  [void]$p.WaitForExit(10000)
  Check $p.HasExited "app exited without asking"
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_archivewrite: all passed' } else { "smoke_archivewrite: $($script:fails) FAILED" }
