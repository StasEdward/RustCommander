# Folder compare and synchronization: Shift+F2 turns compare on and off without trouble;
# Ctrl+Shift+F2 asks "Synchronize these folders?" with the counts, Yes copies what is only
# on one side and the newer files both ways (a file 1 s apart is left alone), and a second
# Ctrl+Shift+F2 then says the folders are identical. Uses target\m4\release; %TEMP% only.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class CP {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
 [DllImport("user32.dll")] static extern bool GetKeyboardState(byte[] s);
 [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] s);
 [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
 static string Text(IntPtr h) { var s = new StringBuilder(2048); GetWindowTextW(h, s, 2048); return s.ToString(); }
 static string Class(IntPtr h) { var c = new StringBuilder(64); GetClassNameW(h, c, 64); return c.ToString(); }
 public static List<KeyValuePair<IntPtr, string>> Windows(uint pid) {
  var l = new List<KeyValuePair<IntPtr, string>>();
  EnumWindows((h, x) => { uint p; GetWindowThreadProcessId(h, out p);
   if (p == pid && IsWindowVisible(h)) l.Add(new KeyValuePair<IntPtr, string>(h, Class(h) + "|" + Text(h))); return true; }, IntPtr.Zero);
  return l;
 }
 public static string DialogText(IntPtr dlg) {
  var sb = new StringBuilder();
  EnumChildWindows(dlg, (h, x) => { if (Class(h) == "Static") sb.Append(Text(h)).Append('\n'); return true; }, IntPtr.Zero);
  return sb.ToString();
 }
 // A key to `target` with Ctrl and/or Shift held in the key state its thread sees.
 public static void KeyWith(IntPtr target, int vk, bool ctrl, bool shift) {
  uint pid; uint tid = GetWindowThreadProcessId(target, out pid); uint me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  var s = new byte[256]; GetKeyboardState(s);
  if (ctrl) { s[0x11] = 0x80; s[0xA2] = 0x80; }
  if (shift) { s[0x10] = 0x80; s[0xA0] = 0x80; }
  SetKeyboardState(s);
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
$t = Join-Path $env:TEMP 'sc-smoke-compare'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
function Make($rel, $text, $time) {
  $p = Join-Path $t $rel
  New-Item -ItemType Directory (Split-Path $p) -Force | Out-Null
  [IO.File]::WriteAllText($p, $text)
  (Get-Item $p).LastWriteTime = $time
}
$base = Get-Date '2024-01-01 12:00:00'
Make 'L\same.txt' 'same' $base
Make 'R\same.txt' 'same' $base.AddSeconds(1)          # within 2 s: left alone
Make 'L\onlyL.txt' 'onlyL' $base
Make 'R\onlyR.txt' 'onlyR' $base
Make 'L\newerL.txt' 'left wins' $base.AddHours(1)
Make 'R\newerL.txt' 'old' $base
Make 'L\newerR.txt' 'old' $base
Make 'R\newerR.txt' 'right wins' $base.AddHours(1)
Make 'L\sub\deep\d.txt' 'deep new' $base.AddHours(2)
Make 'R\sub\deep\d.txt' 'deep old' $base
Make 'L\newdir\n.txt' 'n' $base
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\L`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\R`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Press($dlg, $id) { [void][CP]::PostMessageW($dlg, 0x111, [IntPtr]$id, [CP]::GetDlgItem($dlg, $id)) }
function FindBox($p, $pattern, $ms = 10000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [CP]::Windows([uint32]$p.Id)) {
      if ($w.Value -eq '#32770|Rust Commander') { $text = [CP]::DialogText($w.Key); if ($text -like $pattern) { return @($w.Key, $text) } }
    }
    Start-Sleep -Milliseconds 50
  }
  @([IntPtr]::Zero, '')
}
function WaitText($rel, $text, $ms = 10000) {
  $p = Join-Path $t $rel
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    if ((Test-Path $p) -and ([IO.File]::ReadAllText($p) -eq $text)) { return $true }
    Start-Sleep -Milliseconds 100
  }
  $false
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $list = [CP]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)

  # Shift+F2 on, then off.
  [CP]::KeyWith($list, 0x71, $false, $true)
  Start-Sleep -Milliseconds 1000
  $p.Refresh(); Check (-not $p.HasExited) "Shift+F2: compare on, app alive"
  [CP]::KeyWith($list, 0x71, $false, $true)
  Start-Sleep -Milliseconds 300
  # On again: it stays on during the synchronization and re-compares after it.
  [CP]::KeyWith($list, 0x71, $false, $true)

  # Ctrl+Shift+F2: the question with the counts; Yes.
  [CP]::KeyWith($list, 0x71, $true, $true)
  $box, $text = FindBox $p '*Synchronize these folders?*'
  Check ($box -ne [IntPtr]::Zero) "Ctrl+Shift+F2 asks to synchronize"
  Check ($text -like '*To the right: 4 items*') "to the right: onlyL, newdir, newerL, sub\deep\d ($($text -replace "`n", ' | '))"
  Check ($text -like '*To the left: 2 items*') "to the left: onlyR, newerR"
  if ($box -ne [IntPtr]::Zero) { Press $box 6 }
  Check (WaitText 'R\onlyL.txt' 'onlyL') "onlyL.txt copied to the right"
  Check (WaitText 'R\newdir\n.txt' 'n') "newdir copied to the right"
  Check (WaitText 'R\newerL.txt' 'left wins') "newer left file replaced the right one"
  Check (WaitText 'R\sub\deep\d.txt' 'deep new') "deep newer file replaced at the same relative path"
  Check (WaitText 'L\onlyR.txt' 'onlyR') "onlyR.txt copied to the left"
  Check (WaitText 'L\newerR.txt' 'right wins') "newer right file replaced the left one"
  Check ([IO.File]::ReadAllText("$t\R\same.txt") -eq 'same' -and (Get-Item "$t\R\same.txt").LastWriteTime -eq $base.AddSeconds(1)) "file 1 s apart left alone"
  Start-Sleep -Milliseconds 1500
  # Close the progress windows' summaries if any, then synchronize again: identical.
  [CP]::KeyWith($list, 0x71, $true, $true)
  $box, $text = FindBox $p '*identical*'
  Check ($box -ne [IntPtr]::Zero) "second Ctrl+Shift+F2: the folders are identical ($($text.Trim()))"
  if ($box -ne [IntPtr]::Zero) { Press $box 2 }

  [void]$p.CloseMainWindow(); [void]$p.WaitForExit(5000)
  Check $p.HasExited "app exited"
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_compare: all passed' } else { "smoke_compare: $($script:fails) FAILED" }
