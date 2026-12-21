# Packing (Alt+F5): the dialog offers a name after the item under the cursor, each format
# writes its archive beside the other panel's files and leaves no temporary file, Encrypt
# asks for the password twice, an existing 7z asks Replace (No goes back to the dialog),
# and Move deletes the originals once the archive is complete. Uses target\m4\release;
# files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class KU {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
 [DllImport("user32.dll")] public static extern int GetWindowLongW(IntPtr h, int i);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
 [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] static extern IntPtr SendSb(IntPtr h, uint m, IntPtr w, StringBuilder l);
 public static string GetText(IntPtr h) { var s = new StringBuilder(1024); SendSb(h, 0x0D, (IntPtr)1024, s); return s.ToString(); }
 public static string Text(IntPtr h) { var s = new StringBuilder(1024); GetWindowTextW(h, s, 1024); return s.ToString(); }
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
$t = Join-Path $env:TEMP 'sc-smoke-pack'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\src\data\sub", "$t\dst" | Out-Null
'alpha' | Set-Content "$t\src\data\a.txt"; 'beta' | Set-Content "$t\src\data\sub\b.txt"
'gamma' | Set-Content "$t\src\zz.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`n[Update]`r`nCheckAtStartup=0`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`nTab0Cursor=data`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\dst`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][KU]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function FindWindow($pattern, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [KU]::Windows([uint32]$p.Id)) { if ($w.Value -like $pattern) { return $w.Key } }
    Start-Sleep -Milliseconds 30
  }
  [IntPtr]::Zero
}
function WaitGone($h, $ms = 8000) { $sw = [Diagnostics.Stopwatch]::StartNew(); while ([KU]::IsWindow($h) -and $sw.ElapsedMilliseconds -lt $ms) { Start-Sleep -Milliseconds 30 } }
function WaitFile($path, $ms = 15000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if ((Test-Path $path) -and (Get-Item $path).Length -gt 0) { Start-Sleep -Milliseconds 400; return $true }; Start-Sleep -Milliseconds 50 }
  $false
}
function Click($dlg, $id) { Post ([KU]::GetDlgItem($dlg, $id)) 0xF5 0 0; Start-Sleep -Milliseconds 200 }
function Target($dlg) { [KU]::GetText([KU]::FindWindowExW([KU]::GetDlgItem($dlg, 451), [IntPtr]::Zero, 'Edit', $null)) }
# Files > Pack... (Alt+F5): the dialog.
function Open-Pack { Post $main 0x111 1043 0; FindWindow '#32770|Pack files' }
function Beside { @(Get-ChildItem "$t\dst" -Force | Where-Object { $_.Name -like '*rc-pack*' -or $_.Name -like '*rc-tmp*' }).Count }
# Types into a password box and presses OK.
function Answer($dlg, $text) { [void][KU]::SendText([KU]::GetDlgItem($dlg, 100), 0x000C, [IntPtr]0, $text); Post $dlg 0x111 1 0 }

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1500
  $main = $p.MainWindowHandle

  $formats = @('zip', '7z', 'tar', 'tar.gz', 'tar.bz2', 'tar.xz')
  for ($i = 0; $i -lt $formats.Count; $i++) {
    $f = $formats[$i]
    $d = Open-Pack
    Check ($d -ne [IntPtr]::Zero) "$f`: Alt+F5 opens the Pack dialog"
    if ($d -eq [IntPtr]::Zero) { continue }
    if ($i -eq 0) {
      $prompt = [KU]::Text([KU]::GetDlgItem($d, 450))
      Check ($prompt -eq 'Pack "data" to the archive:') "the prompt names the item ('$prompt')"
    }
    Click $d (460 + $i)
    Check ((Target $d) -eq "$t\dst\data.$f") "$f`: the name is data.$f in the other panel ('$(Target $d)')"
    Post $d 0x111 1 0
    Check (WaitFile "$t\dst\data.$f") "$f`: the archive is written"
    Start-Sleep -Milliseconds 300
    Check ((Beside) -eq 0) "$f`: nothing left beside it"
  }

  # 7z with a password: asked twice.
  Remove-Item "$t\dst\data.7z"
  $d = Open-Pack; [void][KU]::SetForegroundWindow($d); Start-Sleep -Milliseconds 200
  Click $d 465
  Check (-not [KU]::IsWindowEnabled([KU]::GetDlgItem($d, 455))) 'Encrypt is off for tar.xz'
  Click $d 461
  $box = [KU]::GetDlgItem($d, 455)
  Post $box 0x201 1 0x00050005; Post $box 0x202 0 0x00050005; Start-Sleep -Milliseconds 300
  Check ([int][KU]::SendMessageW([KU]::GetDlgItem($d, 455), 0xF0, [IntPtr]0, [IntPtr]0) -eq 1) 'a click checks Encrypt'
  Post $d 0x111 1 0
  $pw = FindWindow '#32770|Password'
  Check ($pw -ne [IntPtr]::Zero) 'Encrypt asks for the password'
  if ($pw -ne [IntPtr]::Zero) {
    Answer $pw 'secret'; WaitGone $pw
    $pw2 = FindWindow '#32770|Password'
    $text = [KU]::Text([KU]::GetDlgItem($pw2, 101))
    Check ($text -like '*again*') "then once more ('$text')"
    Answer $pw2 'secret'
    Check (WaitFile "$t\dst\data.7z") 'the encrypted 7z is written'
  }

  # An existing 7z: Replace? No goes back to the dialog, which is then cancelled.
  $d = Open-Pack; Click $d 461; Post $d 0x111 1 0
  $q = FindWindow '#32770|Rust Commander'
  Check ($q -ne [IntPtr]::Zero) 'an existing 7z asks to replace it'
  if ($q -ne [IntPtr]::Zero) {
    Post $q 0x111 7 0   # No
    $again = FindWindow '#32770|Pack files'
    Check ($again -ne [IntPtr]::Zero) 'No goes back to the dialog'
    if ($again -ne [IntPtr]::Zero) { Post $again 0x111 2 0; WaitGone $again }
  }

  # F2 queues, from the name field.
  $d = Open-Pack; Click $d 460
  $edit = [KU]::FindWindowExW([KU]::GetDlgItem($d, 451), [IntPtr]::Zero, 'Edit', $null)
  [void][KU]::SendText($edit, 0x000C, [IntPtr]0, "$t\dst\queued.zip")
  Post $edit 0x100 0x71 0
  Check (WaitFile "$t\dst\queued.zip") 'F2 queues the pack'

  # The typed extension decides the format.
  $d = Open-Pack; Click $d 461
  $edit = [KU]::FindWindowExW([KU]::GetDlgItem($d, 451), [IntPtr]::Zero, 'Edit', $null)
  [void][KU]::SendText($edit, 0x000C, [IntPtr]0, "$t\dst\typed.zip")
  Post $d 0x111 1 0
  Check (WaitFile "$t\dst\typed.zip") 'a .zip typed with 7z chosen is written'
  $head = [IO.File]::ReadAllBytes("$t\dst\typed.zip")[0..1] -join ','
  Check ($head -eq '80,75') "and it is a zip ($head)"

  # Move into a new zip: the originals go once it is written.
  $d = Open-Pack; Click $d 460; Click $d 457
  [void][KU]::SendText([KU]::FindWindowExW([KU]::GetDlgItem($d, 451), [IntPtr]::Zero, 'Edit', $null), 0x000C, [IntPtr]0, "$t\dst\moved.zip")
  Post $d 0x111 1 0
  Check (WaitFile "$t\dst\moved.zip") 'Move: the zip is written'
  $sw = [Diagnostics.Stopwatch]::StartNew(); while ((Test-Path "$t\src\data") -and $sw.ElapsedMilliseconds -lt 8000) { Start-Sleep -Milliseconds 50 }
  Check (-not (Test-Path "$t\src\data")) 'Move: the folder is gone from the panel'
  Check (Test-Path "$t\src\zz.txt") 'what was not packed stays'

  Post $main 0x10 0 0
  [void]$p.WaitForExit(10000)
  Check $p.HasExited 'app exited'
  Check (-not ([IO.File]::ReadAllText($ini) -match '(?i)secret')) 'no password in the INI'
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_pack: all passed' } else { "smoke_pack: $($script:fails) FAILED" }
