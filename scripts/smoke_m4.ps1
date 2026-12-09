# M4 smoke test (search window). Uses the separate build in target\m4\release, so a running
# copy of the app in target\release is not touched. Files are only created in
# %TEMP%\sc-smoke-m4; the rest of the disk is only read (one cancelled search of C:\).
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-m4'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\data\sub\deep", "$t\other" | Out-Null
'alpha needle' | Set-Content "$t\data\a.txt"
'nothing here' | Set-Content "$t\data\b.txt"
# Cyrillic "Privet" built from code points: PowerShell 5.1 reads BOM-less scripts as ANSI.
$privet = -join [char[]](0x41F, 0x440, 0x438, 0x432, 0x435, 0x442)
[IO.File]::WriteAllText("$t\data\sub\u16.txt", "$privet NEEDLE", [Text.Encoding]::Unicode)
'needle deep' | Set-Content "$t\data\sub\deep\c.log"
'needle locked' | Set-Content "$t\data\locked.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=system
UndocumentedDarkMode=1

[LeftTabs]
Count=1
Active=0
Tab0=$t\other

[RightTabs]
Count=1
Active=0
Tab0=$t\other
"@ | Set-Content $ini

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, System.Text.StringBuilder l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
'@
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function TabCount($h) { [int][W.U]::SendMessageW($h, 0x1304, [IntPtr]0, [IntPtr]0) }
function Txt($h) { $sb = New-Object Text.StringBuilder 1024; [void][W.U]::SendMessageW($h, 0x000D, [IntPtr]1024, $sb); $sb.ToString() }
function SetTxt($d, $id, $s) { [void][W.U]::SendMessageW([W.U]::GetDlgItem($d, $id), 0x000C, [IntPtr]0, $s) }
# BM_CLICK moves the focus to the button like a real click (Enter in the result list means
# "go to file", so a bare WM_COMMAND IDOK is ambiguous).
function Click($d, $id) { [void][W.U]::SendMessageW([W.U]::GetDlgItem($d, $id), 0x00F5, [IntPtr]0, [IntPtr]0) }
function Cmd($d, $id) { [void][W.U]::PostMessageW($d, 0x0111, [IntPtr]$id, [IntPtr]0) }
function WaitStatus($d, $pattern, $sec) {
  $s = [W.U]::GetDlgItem($d, 1016)
  for ($i = 0; $i -lt $sec * 20; $i++) { $x = Txt $s; if ($x -match $pattern) { return $x }; Start-Sleep -Milliseconds 50 }
  return "TIMEOUT: $(Txt $s)"
}

$lock = $null
$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  $t1 = [W.U]::GetDlgItem($main, 200)

  # Alt+F7 (WM_SYSKEYDOWN with the Alt context bit) opens the search window.
  [void][W.U]::PostMessageW($l1, 0x0104, [IntPtr]0x76, [IntPtr](1 -shl 29))
  $d = [IntPtr]::Zero
  for ($i = 0; $i -lt 40 -and $d -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'Find files') }
  "dialog opened: $($d -ne [IntPtr]::Zero); root prefilled: '$((Txt ([W.U]::GetDlgItem($d, 1001))).Replace($t, '%T'))'"
  $rl = [W.U]::GetDlgItem($d, 1015)

  # 1) Name search.
  SetTxt $d 1001 "$t\data"; SetTxt $d 1002 '*.txt'
  Click $d 1
  "name *.txt: $((WaitStatus $d ' in [0-9.]+ s' 10).Replace($t, '%T')) | rows $(Rows $rl) (expect 4)"

  # 2) Content search (UTF-8 + UTF-16LE, case-insensitive) with one file locked.
  $lock = [IO.File]::Open("$t\data\locked.txt", 'Open', 'Read', 'None')
  SetTxt $d 1002 ''; SetTxt $d 1003 'needle'
  Click $d 1
  "content 'needle': $((WaitStatus $d ' in [0-9.]+ s' 10).Replace($t, '%T')) | rows $(Rows $rl) (expect 3: a.txt, u16.txt, c.log; locked.txt reported)"
  $lock.Close(); $lock = $null

  # 3) Feed to panel: new tab in the active (left) panel with the 3 results.
  Cmd $d 1014; Start-Sleep 1
  "feed: left tabs $(TabCount $t1) (expect 2), left rows $(Rows $l1) (expect 4 = .. + 3)"

  # 4) Go to file (cursor is on the first result): left panel shows that file's folder.
  Cmd $d 1013; Start-Sleep 1
  "goto: left rows now $(Rows $l1) (a folder listing, not the 3-item feed)"

  # 5) Cancel: search all of C:\ (read-only), stop after 500 ms.
  SetTxt $d 1001 'C:\'; SetTxt $d 1003 ''; SetTxt $d 1002 ''
  Click $d 1; Start-Sleep -Milliseconds 500
  $sw = [Diagnostics.Stopwatch]::StartNew()
  Cmd $d 1012
  $st = WaitStatus $d 'stopped|in [0-9.]+ s' 5
  "cancel: '$st' after $($sw.ElapsedMilliseconds) ms (incl. polling); rows kept $(Rows $rl)"

  # 6) Close the dialog (Esc = IDCANCEL when idle).
  Cmd $d 2; Start-Sleep 1
  "dialog closed: $(-not [W.U]::IsWindow($d))"

  $p.Refresh(); "alive: $(-not $p.HasExited)"
  $c1 = $p.TotalProcessorTime; Start-Sleep 5; $p.Refresh()
  "idle cpu 5s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms; ws $([math]::Round($p.WorkingSet64/1MB,1)) MB; threads $($p.Threads.Count)"
} finally {
  if ($lock) { $lock.Close() }
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited) code $($p.ExitCode)"
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
