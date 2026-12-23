# Background mode of the progress window: small and full again with the job running, paused and
# queued; the panels keep the focus; two small windows side by side; a conflict and an error
# answered from the background; the summary makes the window full; Esc asks before cancelling;
# both themes. Uses target\m4\release. Files only in %TEMP%\sc-smoke-background.
# -Shots <folder> also saves pictures of the windows there.
param([string]$Shots)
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
 [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
 [StructLayout(LayoutKind.Sequential)] struct GUI { public int cb, flags; public IntPtr active, focus, capture, menu, move, caret; public RECT rc; }
 [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint tid, ref GUI g);
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
 [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
 [DllImport("user32.dll")] public static extern uint GetDpiForSystem();
 static GUI Gui(IntPtr main) { uint p; var g = new GUI(); g.cb = Marshal.SizeOf(typeof(GUI)); GetGUIThreadInfo(GetWindowThreadProcessId(main, out p), ref g); return g; }
 public static IntPtr Active(IntPtr main) { return Gui(main).active; }
 public static IntPtr Focus(IntPtr main) { return Gui(main).focus; }
 public static void Shot(IntPtr h, string file) {
  RECT r; GetWindowRect(h, out r);
  using (var b = new System.Drawing.Bitmap(r.R - r.L, r.B - r.T)) {
   using (var g = System.Drawing.Graphics.FromImage(b)) { var dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
   b.Save(file);
  }
 }
}
'@ -ReferencedAssemblies System.Drawing
[void][CU]::SetThreadDpiAwarenessContext([IntPtr]-4)   # real pixels

$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-background'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\src\a", "$t\src\b", "$t\d1", "$t\d2", "$t\d3", "$t\d4\b" | Out-Null
# a: three small files; b: one 1 GB file (slow enough to be caught and paused).
0..2 | ForEach-Object { "new $_" | Set-Content "$t\src\a\f$_.txt" }
$buf = New-Object byte[] (4MB); (New-Object Random 11).NextBytes($buf)
$fs = [IO.File]::Create("$t\src\b\big.bin"); for ($i = 0; $i -lt 256; $i++) { $fs.Write($buf, 0, $buf.Length) }; $fs.Close()
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
function WriteIni($mode) {
  [IO.File]::WriteAllText($ini, "[Theme]`r`nMode=$mode`r`nUndocumentedDarkMode=1`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d1`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")
}

$script:fails = 0
$scale = [CU]::GetDpiForSystem() / 96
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
function Tmp($dir) { @(Get-ChildItem $dir -Recurse -Force -Filter '*.sc-tmp' -ErrorAction SilentlyContinue).Count }
function Rect($h) { $r = New-Object 'CU+RECT'; [void][CU]::GetWindowRect($h, [ref]$r); $r }
function RectText($r) { "$($r.L),$($r.T) $($r.R - $r.L)x$($r.B - $r.T)" }
function Item($pw, $id) { [CU]::GetDlgItem($pw, $id) }
function Shown($pw, $id) { [CU]::IsWindowVisible((Item $pw $id)) }
function WaitFor([scriptblock]$pred, $ms = 5000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if (& $pred) { return $true }; Start-Sleep -Milliseconds 20 }
  $false
}
function IsSmall($pw) { (Shown $pw 511) -and (Shown $pw 506) -and -not (Shown $pw 501) -and -not (Shown $pw 510) }
# The window gets its size after its controls: wait for that too.
function Wide($pw) { $r = Rect $pw; ($r.R - $r.L) -gt 400 * $scale }
function ToSmall($pw) { Press $pw 509; WaitFor { (IsSmall $pw) -and -not (Wide $pw) } }
function ToFull($pw) { Press $pw 509; WaitFor { (Shown $pw 501) -and (Wide $pw) } }
function Shot($h, $name, $wait = 300) { if ($Shots) { Start-Sleep -Milliseconds $wait; [CU]::Shot($h, (Join-Path $Shots "$name.png")) } }
# The panel (or another child of the main window) has the keyboard, not a job's window.
function PanelHasFocus($p) {
  Start-Sleep -Milliseconds 200
  $m = $p.MainWindowHandle
  ([CU]::Active($m) -eq $m) -and ([CU]::Focus($m) -ne [IntPtr]::Zero)
}
function Overlap($a, $b) { $a.L -lt $b.R -and $b.L -lt $a.R -and $a.T -lt $b.B -and $b.T -lt $a.B }
# Every control that is shown lies within the window.
function Inside($pw) {
  $w = Rect $pw; $ok = $true
  foreach ($id in 500..511 + 2) { if (Shown $pw $id) { $r = Rect (Item $pw $id); if ($r.L -lt $w.L -or $r.R -gt $w.R -or $r.T -lt $w.T -or $r.B -gt $w.B) { $ok = $false } } }
  $ok
}

$p = $null
if ($Shots) { New-Item -ItemType Directory $Shots -Force | Out-Null; $Shots = (Resolve-Path $Shots).Path }
try {
  WriteIni 'dark'
  $p = Start-App
  $main = $p.MainWindowHandle

  "1. small and full again, the job untouched"
  Copy-Ok $p 2 "$t\d1"
  $w1 = Progress $p
  Check ($w1 -ne [IntPtr]::Zero) 'progress window'
  Press $w1 508
  Check (WaitPaused $w1 $true) 'paused'
  $full = Rect $w1
  Shot $w1 'full-dark'
  Check (ToSmall $w1) 'Background makes it small'
  $small = Rect $w1; $mr = Rect $main
  Check (($small.R - $small.L) -lt ($full.R - $full.L) -and ($small.B - $small.T) -lt ($full.B - $full.T)) "smaller ($(RectText $full) -> $(RectText $small))"
  Check ($small.R -le $mr.R -and $small.B -le $mr.B -and $small.R -gt $mr.R - 60 -and $small.B -gt $mr.B - 60) "in the corner of the main window ($(RectText $mr))"
  Check (Inside $w1) 'controls within the small window'
  Check (PanelHasFocus $p) 'the panel has the focus'
  Check ([CU]::Text((Item $w1 509)) -eq 'Foreground') 'button says Foreground'
  Check ([CU]::Text((Item $w1 508)) -eq 'Resume' -and [CU]::Text((Item $w1 506)) -like '*% · paused'.Replace('·', [string][char]0xB7)) "paused in small ('$([CU]::Text((Item $w1 506)))')"
  Shot $w1 'small-paused-dark'
  $a = BarPos $w1
  Press $w1 508
  Check (WaitFor { (BarPos $w1) -gt $a }) 'Resume in small: the bar moves'
  Shot $w1 'small-running-dark' 0
  Press $w1 508
  Check (WaitPaused $w1 $true) 'Pause in small'
  Check (ToFull $w1) 'Foreground makes it full'
  Check ((RectText (Rect $w1)) -eq (RectText $full)) "same place and size ($(RectText (Rect $w1)))"
  Check ([CU]::Text((Item $w1 501)) -like '*big.bin' -and [CU]::Text((Item $w1 508)) -eq 'Resume') 'full state is there'
  Check ([CU]::Text($w1) -like '*(paused)') "still paused ('$([CU]::Text($w1))')"
  Check (Inside $w1) 'controls within the full window'

  "2. queued jobs and two small windows"
  Copy-Queue $p 2 "$t\d2"
  $q1 = Find $p { param($h) $h -ne $w1 -and ([CU]::Text($h) -like 'Copying*') }
  Press $q1 508; Check (WaitPaused $q1 $true) 'second job paused'
  Copy-Queue $p 2 "$t\d3"
  $q2 = Find $p { param($h) $h -ne $w1 -and $h -ne $q1 -and [CU]::Text($h) -like 'Waiting*' -and [CU]::IsWindowVisible($h) }
  Check ($q2 -ne [IntPtr]::Zero) 'queued job'
  Check ((ToSmall $w1) -and (ToSmall $q1) -and (ToSmall $q2)) 'three in the background'
  $r1 = Rect $w1; $r2 = Rect $q1; $r3 = Rect $q2
  Check (-not (Overlap $r1 $r2) -and -not (Overlap $r2 $r3) -and -not (Overlap $r1 $r3)) "side by side ($(RectText $r1); $(RectText $r2); $(RectText $r3))"
  Check ([CU]::Text((Item $q2 506)) -eq 'Waiting in queue') 'the queued one says so'
  Shot $q2 'small-queued-dark'
  Check (PanelHasFocus $p) 'the panel has the focus'

  "3. Esc and the close box ask first"
  foreach ($how in 'Esc', 'close box') {
    if ($how -eq 'Esc') { Post (Item $q2 508) 0x100 0x1B 0 } else { Post $q2 0x10 0 0 }
    $mb = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'Copy' }
    Check ($mb -ne [IntPtr]::Zero) "$how asks"
    Click $mb 7   # No
    Check ((WaitGone $mb 3000) -and (IsSmall $q2)) 'No: still there, still small'
    Check (PanelHasFocus $p) 'the panel has the focus again'
  }
  Press $q2 2
  $mb = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'Copy' }
  Click $mb 6   # Yes
  Check (WaitGone $q2 5000) 'Yes: cancelled and closed'
  Press $q1 508
  Check (WaitGone $q1 60000) 'a job that ends well closes its small window'
  Check ((Get-Item "$t\d2\b\big.bin").Length -eq 1GB) 'its file is complete'

  "4. switching again and again does not move or grow it"
  $before = Rect $w1
  Check (ToFull $w1) 'full'; Check (ToSmall $w1) 'and small again'
  Check ((RectText (Rect $w1)) -eq (RectText $before)) 'same size and place after two more switches'

  "5. conflict and error in the background"
  # Queued behind another job and sent to the background before it starts, so its questions
  # come while it is small. zz.txt is locked in the target; the junction makes the summary.
  Copy-Queue $p 2 "$t\d2"
  $q0 = Find $p { param($h) $h -ne $w1 -and [CU]::Text($h) -like 'Copying*' -and [CU]::IsWindowVisible($h) }
  $q = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'File exists' } 3000
  Check ($q -ne [IntPtr]::Zero -and [CU]::Active($main) -eq $q) 'in the full window a question takes the focus, as before'
  New-Item -ItemType Directory "$t\src\c", "$t\d4\c" | Out-Null
  'new' | Set-Content "$t\src\c\z.txt"; 'new' | Set-Content "$t\src\c\zz.txt"
  'old' | Set-Content "$t\d4\c\z.txt"; 'old' | Set-Content "$t\d4\c\zz.txt"
  cmd /c mklink /J "$t\src\c\link" "$t\src\a" | Out-Null
  $lock = [IO.File]::Open("$t\d4\c\zz.txt", 'Open', 'Read', 'None')
  Start-Sleep -Milliseconds 800
  Copy-Queue $p 3 "$t\d4"
  $w = Find $p { param($h) [CU]::Text($h) -like 'Waiting*' -and [CU]::IsWindowVisible($h) }
  Check (ToSmall $w) 'small while it waits'
  Press $q 624   # Skip: the job ahead ends, this one starts
  $asked = 0; $errors = 0; $end = $false
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while (-not $end -and $sw.ElapsedMilliseconds -lt 30000) {
    $q = Find $p { param($h) $h -ne $w -and $h -ne $q0 -and [CU]::IsWindowVisible($h) -and ([CU]::Text($h) -in 'File exists', 'Error') } 500
    if ($q -ne [IntPtr]::Zero) {
      $kind = [CU]::Text($q)
      Check (PanelHasFocus $p) "'$kind' does not take the focus"
      Check (-not [CU]::IsWindowEnabled($w) -and (IsSmall $w)) 'its job window waits, small'
      Shot $q "question-$($kind.Split(' ')[0])-dark"
      if ($kind -eq 'File exists') { $asked++; Press $q 620 } else { $errors++; Press $q 631 }
      [void](WaitGone $q 3000)
      Check (PanelHasFocus $p) 'after the answer the panel has the focus'
    }
    $end = [CU]::Text($w) -eq 'Copy finished'
  }
  Check ($asked -ge 1) "conflicts asked ($asked)"
  Check ($errors -eq 1) "errors asked ($errors)"
  Check $end 'finished with a summary'
  Check ((Shown $w 507) -and -not (Shown $w 511) -and -not (Shown $w 509) -and -not (Shown $w 508)) 'the summary is shown, the rest is not'
  Check ([CU]::GetText((Item $w 507)) -like '*Links not copied: 1*link*') "it names the link ('$([CU]::GetText((Item $w 507)).Replace("`r`n", ' / '))')"
  Check (((Rect $w).R - (Rect $w).L) -eq ($full.R - $full.L)) 'at full size'
  Check (Inside $w) 'controls within it'
  Check (PanelHasFocus $p) 'the summary does not take the focus'
  Shot $w 'summary-dark'
  $lock.Close()
  Check ((Get-Content "$t\d4\c\z.txt") -eq 'new') 'the answer Overwrite was obeyed'
  Check ([CU]::Text((Item $w1 508)) -eq 'Resume' -and (IsSmall $w1)) 'the paused job beside it is untouched'
  Press $w1 508; Check (WaitGone $w1 60000) 'and goes on to its end'
  Press $w 2; Check (WaitGone $w 3000) 'Close closes it'
  Post $main 0x10 0 0
  Check ($p.WaitForExit(5000)) 'app exits'

  "6. light theme; exit with a job in the background"
  WriteIni 'light'
  $p = Start-App
  Copy-Ok $p 2 "$t\d4"
  $w = Progress $p
  Press $w 508; Check (WaitPaused $w $true) 'paused'
  Shot $w 'full-light'
  Check (ToSmall $w) 'small'
  Shot $w 'small-paused-light'
  Shot $p.MainWindowHandle 'main-light'
  Post $p.MainWindowHandle 0x112 0xF060 0
  $mb = Find $p { param($h) [CU]::IsWindowVisible($h) -and [CU]::Text($h) -eq 'Rust Commander' }
  Click $mb 6
  Check ($p.WaitForExit(8000)) 'app exited'
  Check ((Tmp $t) -eq 0) 'no .sc-tmp left'
} finally {
  if ($lock) { $lock.Close() }
  if ($p -and -not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 1; if (-not $p.HasExited) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
if ($script:fails -gt 0) { "smoke_background: $($script:fails) FAILED"; exit 1 } else { "smoke_background: all passed" }
