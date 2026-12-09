# RAR smoke test: Enter on a middle volume opens the whole set, F5 extracts the file split
# across the volumes, Enter on an archive with encrypted names asks for the password (a
# wrong one asks again), and the session saved at exit holds no inner name of that archive.
# Uses target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class RU {
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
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
$data = "$root\crates\sc-core\tests\data\rar"
$t = Join-Path $env:TEMP 'sc-smoke-rar'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\src", "$t\d1" | Out-Null
foreach ($n in 'multivol.part1.rar', 'multivol.part2.rar', 'multivol.part3.rar', 'header_encrypted.rar') {
  Copy-Item "$data\$n" "$t\src\$n"
}
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`nUndocumentedDarkMode=1`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d1`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][RU]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function Rows($list) { [int][RU]::SendMessageW($list, 0x1004, [IntPtr]0, [IntPtr]0) }
function Key($list, $vk) { Post $list 0x100 $vk 0 }
function GoRow($list, $row) { Key $list 0x24; for ($i = 0; $i -lt $row; $i++) { Key $list 0x28 }; Start-Sleep -Milliseconds 200 }
function WaitRows($list, $n, $ms = 8000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if ((Rows $list) -eq $n) { Start-Sleep -Milliseconds 150; return $true }; Start-Sleep -Milliseconds 30 }
  $false
}
function FindWindow($p, $pattern, $ms = 8000, $not = [IntPtr]::Zero) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) {
    foreach ($w in [RU]::Windows([uint32]$p.Id)) { if ($w.Value -like $pattern -and $w.Key -ne $not) { return $w.Key } }
    Start-Sleep -Milliseconds 30
  }
  [IntPtr]::Zero
}
function WaitFile($path, $ms = 10000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { if (Test-Path $path) { Start-Sleep -Milliseconds 300; return $true }; Start-Sleep -Milliseconds 50 }
  $false
}
# Types into the password dialog and presses OK.
function Answer($dlg, $text) {
  [void][RU]::SendText([RU]::GetDlgItem($dlg, 100), 0x000C, [IntPtr]0, $text)
  Post $dlg 0x111 1 0
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $list = [RU]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  [void][RU]::SetForegroundWindow($main)
  # .., header_encrypted.rar, multivol.part1..3.rar
  Check (WaitRows $list 5) "start: .. and four RAR files (rows $(Rows $list))"

  # Enter on the middle volume: the whole set (.., random_4k.bin).
  GoRow $list 3; Key $list 0x0D
  Check (WaitRows $list 2) "Enter on multivol.part2.rar lists the set (rows $(Rows $list), expect 2)"

  # F5 the split file to the other panel.
  GoRow $list 1; Key $list 0x74
  $dlg = FindWindow $p '#32770|Copy'
  Check ($dlg -ne [IntPtr]::Zero) "F5 in the RAR set opens the Copy dialog"
  if ($dlg -ne [IntPtr]::Zero) {
    $combo = [RU]::FindWindowExW($dlg, [IntPtr]::Zero, 'ComboBox', $null)
    $edit = [RU]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $null)
    Post $edit 0x100 0x0D 0
    Check (WaitFile "$t\d1\random_4k.bin") "F5 extracted the file split across three volumes"
    Check ((Test-Path "$t\d1\random_4k.bin") -and ((Get-Item "$t\d1\random_4k.bin").Length -eq 4096)) "its size is 4096 bytes"
  }

  # Back out, then Enter on the archive with encrypted names: the password dialog.
  Start-Sleep -Milliseconds 500
  [void][RU]::SetForegroundWindow($main)
  GoRow $list 0; Key $list 0x0D
  [void](WaitRows $list 5)
  GoRow $list 1; Key $list 0x0D
  $pw = FindWindow $p '#32770|Password'
  Check ($pw -ne [IntPtr]::Zero) "Enter on header_encrypted.rar asks for the password"
  if ($pw -ne [IntPtr]::Zero) {
    Answer $pw 'wrong'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([RU]::IsWindow($pw) -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 30 }
    $again = FindWindow $p '#32770|Password' 15000
    Check ($again -ne [IntPtr]::Zero) "a wrong password asks again"
    if ($again -ne [IntPtr]::Zero) {
      $prompt = [RU]::Text([RU]::GetDlgItem($again, 101))
      Check ($prompt -like 'Wrong password*') "the dialog says it was wrong ('$prompt')"
      Answer $again 'password'
      $sw = [Diagnostics.Stopwatch]::StartNew()
      while ((Rows $list) -eq 5 -and $sw.ElapsedMilliseconds -lt 15000) { Start-Sleep -Milliseconds 50 }
      Start-Sleep -Milliseconds 300
      $n = Rows $list
      Check ($n -ge 2 -and $n -ne 5) "the right password lists the archive (rows $n)"
    }
  }

  # Exit: the session keeps the archive's folder, not its encrypted inner names.
  Post $main 0x10 0 0
  [void]$p.WaitForExit(10000)
  Check $p.HasExited "app exited"
  $saved = [IO.File]::ReadAllText($ini)
  Check ($saved -notmatch 'header_encrypted\.rar\\') "no path inside the encrypted archive in the session"
  Check ($saved -match 'Tab0Cursor=header_encrypted\.rar') "the tab is saved on the archive in its folder"
  Check ($saved -notmatch '(?i)wrong|=password') "no password text in the INI"
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_rar: all passed' } else { "smoke_rar: $($script:fails) FAILED" }
