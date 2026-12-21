# Passwords of zip and 7z: Enter on a 7z with encrypted names asks for the password (a wrong
# one asks again), F3 on an encrypted zip entry asks and then views it, F5 of an encrypted 7z
# file asks once the Copy dialog is answered and extracts it, and no password reaches the INI. Uses
# target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class PU {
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
$data = "$root\crates\sc-core\tests\data\encrypted"
$t = Join-Path $env:TEMP 'sc-smoke-pw'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\src", "$t\d1" | Out-Null
foreach ($n in 'encrypted.zip', 'encrypted_data.7z', 'encrypted_names.7z') {
  Copy-Item "$data\$n" "$t\src\$n"
}
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`nUndocumentedDarkMode=1`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\src`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d1`r`n`r`n[Window]`r`nLeft=100`r`nTop=100`r`nRight=1200`r`nBottom=800`r`nMaximized=0`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Post($h, $m, $w, $l) { [void][PU]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
function Rows($list) { [int][PU]::SendMessageW($list, 0x1004, [IntPtr]0, [IntPtr]0) }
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
    foreach ($w in [PU]::Windows([uint32]$p.Id)) { if ($w.Value -like $pattern -and $w.Key -ne $not) { return $w.Key } }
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
  [void][PU]::SendText([PU]::GetDlgItem($dlg, 100), 0x000C, [IntPtr]0, $text)
  Post $dlg 0x111 1 0
}
# The password dialog, answered: a wrong one first if $wrong (it must ask again, saying so).
function Password($what, $wrong) {
  $pw = FindWindow $p '#32770|Password'
  Check ($pw -ne [IntPtr]::Zero) "$what asks for the password"
  if ($pw -eq [IntPtr]::Zero) { return }
  if ($wrong) {
    Answer $pw 'wrong'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([PU]::IsWindow($pw) -and $sw.ElapsedMilliseconds -lt 5000) { Start-Sleep -Milliseconds 30 }
    $pw = FindWindow $p '#32770|Password' 15000
    Check ($pw -ne [IntPtr]::Zero) "$what`: a wrong password asks again"
    if ($pw -eq [IntPtr]::Zero) { return }
    $prompt = [PU]::Text([PU]::GetDlgItem($pw, 101))
    Check ($prompt -like 'Wrong password*') "$what`: the dialog says it was wrong ('$prompt')"
  }
  Answer $pw 'secret'
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $list = [PU]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  [void][PU]::SetForegroundWindow($main)
  # .., encrypted.zip, encrypted_data.7z, encrypted_names.7z
  Check (WaitRows $list 4) "start: .. and three archives (rows $(Rows $list))"

  # 7z with encrypted names: nothing is listed without the password.
  GoRow $list 3; Key $list 0x0D
  Password 'Enter on encrypted_names.7z' $true
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ((Rows $list) -ne 3 -and $sw.ElapsedMilliseconds -lt 15000) { Start-Sleep -Milliseconds 50 }
  Check ((Rows $list) -eq 3) "the right password lists it: .., first.txt, second.txt (rows $(Rows $list))"

  # zip: it lists at once; F3 on an encrypted entry asks, then shows it.
  GoRow $list 0; Key $list 0x0D; [void](WaitRows $list 4)
  GoRow $list 1; Key $list 0x0D
  Check (WaitRows $list 4) "Enter on encrypted.zip lists it without a password (rows $(Rows $list))"
  GoRow $list 1; Key $list 0x72
  Password 'F3 on aes.txt' $true
  $v = FindWindow $p '*|*aes.txt - Viewer' 15000
  Check ($v -ne [IntPtr]::Zero) "the viewer shows aes.txt"
  if ($v -ne [IntPtr]::Zero) { Post $v 0x10 0 0; Start-Sleep -Milliseconds 400 }
  # The same archive again: its password is kept, no question.
  [void][PU]::SetForegroundWindow($main)
  GoRow $list 3; Key $list 0x72
  $v = FindWindow $p '*|*zipcrypto.txt - Viewer' 15000
  Check ($v -ne [IntPtr]::Zero) "zipcrypto.txt opens with the kept password"
  if ($v -ne [IntPtr]::Zero) { Post $v 0x10 0 0; Start-Sleep -Milliseconds 400 }

  # 7z with encrypted data: F5 asks before the job, then extracts.
  [void][PU]::SetForegroundWindow($main)
  GoRow $list 0; Key $list 0x0D; [void](WaitRows $list 4)
  GoRow $list 2; Key $list 0x0D
  Check (WaitRows $list 3) "encrypted_data.7z lists without a password (rows $(Rows $list))"
  GoRow $list 2; Key $list 0x74
  $dlg = FindWindow $p '#32770|Copy'
  Check ($dlg -ne [IntPtr]::Zero) "F5 of second.txt opens the Copy dialog"
  if ($dlg -ne [IntPtr]::Zero) {
    $combo = [PU]::FindWindowExW($dlg, [IntPtr]::Zero, 'ComboBox', $null)
    $edit = [PU]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $null)
    Post $edit 0x100 0x0D 0
    Password 'OK of the Copy dialog' $false
    Check (WaitFile "$t\d1\second.txt") "F5 extracted second.txt"
    Check ((Get-Content "$t\d1\second.txt" -Raw) -eq "second`r`n") "with its text"
  }

  Post $main 0x10 0 0
  [void]$p.WaitForExit(10000)
  Check $p.HasExited "app exited"
  $saved = [IO.File]::ReadAllText($ini)
  Check ($saved -notmatch '(?i)secret|wrong') "no password text in the INI"
  Check ($saved -notmatch 'encrypted_names\.7z\\') "no path inside the archive with encrypted names"
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_passwords: all passed' } else { "smoke_passwords: $($script:fails) FAILED" }
