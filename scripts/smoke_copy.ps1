# Copy smoke test: F5 + Enter, F5 + F2 queue (two windows, "Waiting in queue"), Pause/Resume,
# conflict answered with Skip all, exit (Alt+F4 style) during a paused job. Uses target\m4\release
# so a running copy in target\release is untouched. Files only in %TEMP%\sc-smoke-copy.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class CU {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, string l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, StringBuilder l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
 public static string GetText(IntPtr h) { var s = new StringBuilder(4096); SendMessageW(h, 0x0D, (IntPtr)4096, s); return s.ToString(); }
 public static string Text(IntPtr h) { var s = new StringBuilder(512); GetWindowTextW(h, s, 512); return s.ToString(); }
 public static List<IntPtr> Dialogs(uint pid) {
  var l = new List<IntPtr>();
  EnumWindows((h, x) => { uint p; GetWindowThreadProcessId(h, out p); var s = new StringBuilder(64); GetClassNameW(h, s, 64); if (p == pid && s.ToString() == "#32770") l.Add(h); return true; }, IntPtr.Zero);
  return l;
 }
 // Polls without sleeping: a fast copy's window lives only a few tens of milliseconds.
 public static IntPtr WaitTitle(uint pid, string a, string b, int ms) {
  var sw = System.Diagnostics.Stopwatch.StartNew();
  while (sw.ElapsedMilliseconds < ms) {
   foreach (var h in Dialogs(pid)) { var x = Text(h); if (x.StartsWith(a) || x.StartsWith(b)) return h; }
   System.Threading.Thread.Sleep(0);
  }
  return IntPtr.Zero;
 }
}
'@

$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-copy'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\src\a", "$t\src\b", "$t\d1", "$t\d2", "$t\d3", "$t\d4", "$t\d5" | Out-Null

# a: 50 files x 4 MB of random bytes; b: one 300 MB file (slow enough to pause and queue behind).
$rnd = New-Object Random 11; $buf = New-Object byte[] (4MB); $rnd.NextBytes($buf)
for ($i = 0; $i -lt 50; $i++) { [IO.File]::WriteAllBytes("$t\src\a\f$i.bin", $buf) }
$fs = [IO.File]::Create("$t\src\b\big.bin"); for ($i = 0; $i -lt 75; $i++) { $fs.Write($buf, 0, $buf.Length) }; $fs.Close()
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
function WriteIni($right) {
  [IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`nUndocumentedDarkMode=1`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$right`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")
}

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][CU]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function Click($dlg, $id) { Post ([CU]::GetDlgItem($dlg, $id)) 0xF5 0 0 }
# Progress window buttons get the WM_COMMAND (BN_CLICKED) that a click sends, not BM_CLICK.
# Progress windows never take the focus, and BM_CLICK on a button of an inactive dialog that
# had focused that button before (Pause, once another window was activated) is lost: the
# button's own SetFocus in WM_LBUTTONDOWN activates the dialog, which gives the focus back to
# the button, and the WM_KILLFOCUS that follows drops the mouse capture and the click with it.
# The BM_CLICK docs warn about inactive dialogs; a real mouse click activates the window first.
function Press($dlg, $id) { Post $dlg 0x111 $id ([CU]::GetDlgItem($dlg, $id)) }
function PauseText($pw) { [CU]::Text([CU]::GetDlgItem($pw, 508)) }
# Waits until the window shows the job paused ($on) or running: title and button text.
function WaitPaused($pw, $on, $ms = 3000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $want = if ($on) { 'Resume' } else { 'Pause' }
  while ($sw.ElapsedMilliseconds -lt $ms) {
    if ((([CU]::Text($pw) -like '*(paused)') -eq $on) -and (PauseText $pw) -eq $want) { return $true }
    Start-Sleep -Milliseconds 20
  }
  $false
}
function PausedWhat($pw) { "title '$([CU]::Text($pw))', button '$(PauseText $pw)'" }
function Start-App() {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $p
}
function Find($p, [scriptblock]$pred, $ms = 5000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($h in [CU]::Dialogs([uint32]$p.Id)) { if (& $pred $h) { return $h } }
    Start-Sleep -Milliseconds 20
  }
  [IntPtr]::Zero
}
function Progress($p, $ms = 5000) { [CU]::WaitTitle([uint32]$p.Id, 'Copying', 'Waiting', $ms) }
function ProgressAll($p) { @([CU]::Dialogs([uint32]$p.Id) | Where-Object { $x = [CU]::Text($_); $x -like 'Copying*' -or $x -like 'Waiting*' }) }
function BarPos($pw) { [int][CU]::SendMessageW([CU]::GetDlgItem($pw, 511), 0x408, [IntPtr]0, [IntPtr]0) }
function WaitGone($h, $ms) { $sw = [Diagnostics.Stopwatch]::StartNew(); while ([CU]::IsWindow($h) -and $sw.ElapsedMilliseconds -lt $ms) { Start-Sleep -Milliseconds 50 }; -not [CU]::IsWindow($h) }
# Selects folder $row of the left panel (1 = a, 2 = b), opens F5 and sets the target.
function OpenF5($p, $row, $target) {
  $main = $p.MainWindowHandle
  $list = [CU]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  [void][CU]::SetForegroundWindow($main)
  Post $list 0x100 0x24 0; for ($i = 0; $i -lt $row; $i++) { Post $list 0x100 0x28 0 }
  Start-Sleep -Milliseconds 300
  Post $list 0x100 0x74 0
  $dlg = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'Copy' }
  if ($dlg -eq [IntPtr]::Zero) { throw 'no F5 dialog' }
  $combo = [CU]::FindWindowExW($dlg, [IntPtr]::Zero, 'ComboBox', $null)
  $edit = [CU]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $null)
  [void][CU]::SendMessageW($edit, 0x0C, [IntPtr]::Zero, $target)   # WM_SETTEXT
  [pscustomobject]@{ Dlg = $dlg; Edit = $edit }
}
function Copy-Ok($p, $row, $target) { $d = OpenF5 $p $row $target; Post $d.Edit 0x100 0x0D 0 }
function Copy-Queue($p, $row, $target) { $d = OpenF5 $p $row $target; Click $d.Dlg 406 }   # F2 Queue
function Count($dir) { @(Get-ChildItem $dir -Recurse -File -Force -ErrorAction SilentlyContinue).Count }
function Tmp($dir) { @(Get-ChildItem $dir -Recurse -Force -Filter '*.sc-tmp' -ErrorAction SilentlyContinue).Count }

$p = $null
try {
  # ---- 1. F5 + Enter: 50 files ------------------------------------------------------------
  "1. F5 + Enter copies 50 files"
  WriteIni "$t\d1"
  $p = Start-App
  Copy-Ok $p 1 "$t\d1"
  $pw = Progress $p
  Check ($pw -ne [IntPtr]::Zero) 'progress window appeared'
  if ($pw -ne [IntPtr]::Zero) { Check (WaitGone $pw 60000) 'progress window closed by itself' }
  Check ((Count "$t\d1\a") -eq 50) "target has 50 files (got $(Count "$t\d1\a"))"
  $same = $true; 0..49 | ForEach-Object { if ((Get-Item "$t\d1\a\f$_.bin").Length -ne 4MB) { $same = $false } }
  Check $same 'all targets are 4 MB'
  Check ((Tmp $t) -eq 0) 'no .sc-tmp left'

  # ---- 2+3. F5 + F2 twice (queue), Pause / Resume ---------------------------------------
  "2. F5 + F2 twice: two windows, second waits; 3. Pause / Resume"
  Copy-Queue $p 2 "$t\d2"
  $w1 = Progress $p
  Check ($w1 -ne [IntPtr]::Zero) 'first progress window'
  Press $w1 508   # Pause at once, so the first job cannot finish before the second is queued
  Check (WaitPaused $w1 $true) "first job paused ($(PausedWhat $w1))"
  Copy-Queue $p 2 "$t\d3"
  $w2 = Find $p { param($h) $h -ne $w1 -and ([CU]::Text($h) -like 'Waiting*' -or [CU]::Text($h) -like 'Copying*') }
  Check ($w2 -ne [IntPtr]::Zero) 'second progress window'
  Start-Sleep -Milliseconds 600
  Check ((ProgressAll $p).Count -eq 2) 'two progress windows'
  Check ([CU]::Text($w2) -like 'Waiting*') "second shows 'Waiting in queue' ('$([CU]::Text($w2))')"
  if ((BarPos $w1) -eq 0) {
    # Paused before its first chunk: let the copy start, then pause again, so the frozen
    # check below is about a copy that was moving.
    Press $w1 508
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path "$t\d2\b\big.bin") -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 5 }
    Press $w1 508
    Check (WaitPaused $w1 $true) "first job paused again ($(PausedWhat $w1))"
    Start-Sleep -Milliseconds 500
  }
  $a = BarPos $w1
  Check ($a -gt 0) "copy had started before the frozen check (bar $a)"
  Start-Sleep -Milliseconds 1000
  $b = BarPos $w1
  Check ($a -eq $b) "paused: bar frozen for 1 s ($a -> $b)"
  Check ([CU]::Text($w1) -like '*(paused)') "still paused ($(PausedWhat $w1))"
  Check ([CU]::Text($w2) -like 'Waiting*') 'second still waiting while first is paused'
  Press $w1 508   # Resume: one press must do
  Check (WaitGone $w1 60000) 'first window closed after one Resume'
  Check (WaitGone $w2 60000) 'second window closed after the first finished'
  foreach ($d in 'd2', 'd3') {
    $f = "$t\$d\b\big.bin"
    Check ((Test-Path $f) -and (Get-Item $f).Length -eq 300MB) "$d\b\big.bin complete"
  }
  Check ((Tmp $t) -eq 0) 'no .sc-tmp left'

  # ---- 4. Conflict, Skip all ----------------------------------------------------------
  "4. conflict answered with Skip all"
  'old' | Set-Content "$t\d1\a\f0.bin"; 'old2' | Set-Content "$t\d1\a\f7.bin"
  $before = @{}; Get-ChildItem "$t\d1" -Recurse -File | ForEach-Object { $before[$_.FullName] = "$($_.Length)|$($_.LastWriteTimeUtc.Ticks)" }
  Copy-Ok $p 1 "$t\d1"
  $q = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'File exists' } 10000
  Check ($q -ne [IntPtr]::Zero) 'conflict dialog appeared'
  if ($q -ne [IntPtr]::Zero) { Click $q 625 }   # Skip all
  # Files skipped by the user's own answer do not keep a summary window open.
  $sum = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'Copy finished' } 3000
  Check ($sum -eq [IntPtr]::Zero) 'no summary window after Skip all'
  if ($sum -ne [IntPtr]::Zero) { Click $sum 2; [void](WaitGone $sum 3000) }
  Start-Sleep -Milliseconds 500
  $changed = 0; Get-ChildItem "$t\d1" -Recurse -File | ForEach-Object { if ($before[$_.FullName] -ne "$($_.Length)|$($_.LastWriteTimeUtc.Ticks)") { $changed++ } }
  Check ($changed -eq 0) "targets unchanged ($changed changed)"
  Check ((Count "$t\d1") -eq $before.Count) 'no files added'
  Check ((Get-Content "$t\d1\a\f0.bin") -eq 'old') 'f0.bin still old'
  Check ((ProgressAll $p).Count -eq 0) 'no progress window left'
  Post $p.MainWindowHandle 0x10 0 0
  Check ($p.WaitForExit(5000)) 'app exits with no jobs'

  # ---- 5. Alt+F4 during a paused job, Yes ---------------------------------------------
  "5. Alt+F4 during a paused job, answered Yes"
  WriteIni "$t\d5"
  $p = Start-App
  Copy-Ok $p 2 "$t\d5"
  $pw = Progress $p
  Check ($pw -ne [IntPtr]::Zero) 'progress window appeared'
  Press $pw 508   # Pause
  Check (WaitPaused $pw $true) "job paused ($(PausedWhat $pw))"
  Start-Sleep -Milliseconds 500
  Post $p.MainWindowHandle 0x112 0xF060 0   # WM_SYSCOMMAND SC_CLOSE, what Alt+F4 sends
  $mb = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'Rust Commander' } 5000
  Check ($mb -ne [IntPtr]::Zero) 'exit question appeared'
  if ($mb -ne [IntPtr]::Zero) {
    $msg = [CU]::GetText([CU]::GetDlgItem($mb, 65535))
    Check ($msg -like '1 operation is running*') "singular question ('$msg')"
    Click $mb 6   # Yes
  }
  Check ($p.WaitForExit(8000)) 'app exited after Yes'
  Check ((Tmp $t) -eq 0) 'no .sc-tmp left'
  Check ((Count "$t\d5") -eq 0) "no partial files in target ($(Count "$t\d5") found)"
} finally {
  if ($p -and -not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 1; if (-not $p.HasExited) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
if ($script:fails -gt 0) { "smoke_copy: $($script:fails) FAILED"; exit 1 } else { "smoke_copy: all passed" }

