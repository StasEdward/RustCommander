# M3 smoke test (tabs): works only inside %TEMP%\sc-smoke-m3. Restores the user's INI afterwards.
# No file operations are triggered from the app; only folders created here are touched.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\release\RustCommander.exe"
$ini = "$root\target\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-m3'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\a", "$t\b", "$t\c", "$t\r" | Out-Null
1..2 | ForEach-Object { 'x' | Set-Content "$t\a\a$_.txt" }
1..4 | ForEach-Object { 'x' | Set-Content "$t\b\b$_.txt" }
1..6 | ForEach-Object { 'x' | Set-Content "$t\c\c$_.txt" }
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=system
UndocumentedDarkMode=1

[Panels]
LeftPath=$t\a
RightPath=$t\r

[LeftTabs]
Count=3
Active=1
Tab0=$t\a
Tab0Sort=name,asc
Tab1=$t\b
Tab1Sort=size,desc
Tab1Cursor=b3.txt
Tab2=$t\c
Tab2Sort=name,desc

[RightTabs]
Count=1
Active=0
Tab0=$t\r
"@ | Set-Content $ini

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
'@
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }       # LVM_GETITEMCOUNT
function Cur($l) { [int][W.U]::SendMessageW($l, 0x100C, [IntPtr]-1, [IntPtr]3) }        # LVM_GETNEXTITEM focused|selected
function TabCount($h) { [int][W.U]::SendMessageW($h, 0x1304, [IntPtr]0, [IntPtr]0) }    # TCM_GETITEMCOUNT
function TabSel($h) { [int][W.U]::SendMessageW($h, 0x130B, [IntPtr]0, [IntPtr]0) }      # TCM_GETCURSEL
function TabFocus($h, $i) { [void][W.U]::SendMessageW($h, 0x1330, [IntPtr]$i, [IntPtr]0) } # TCM_SETCURFOCUS (sends TCN_SELCHANGE)

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  $l2 = [W.U]::FindWindowExW($main, $l1, 'SysListView32', $null)
  $t1 = [W.U]::GetDlgItem($main, 200); $t2 = [W.U]::GetDlgItem($main, 201)
  "restore: left tabs $(TabCount $t1) (expect 3), active $(TabSel $t1) (expect 1); right tabs $(TabCount $t2) (expect 1)"
  "restore: left rows $(Rows $l1) (expect 5 = .. + 4 files in b), cursor row $(Cur $l1) (b3.txt under size desc; all equal size, so name order decides)"

  # Inactive, never-loaded tab c gets new files; it must show them when activated.
  'x' | Set-Content "$t\c\late.txt"
  TabFocus $t1 2; Start-Sleep 1
  "switch to tab 2: active $(TabSel $t1) (expect 2), rows $(Rows $l1) (expect 8 = .. + 7)"

  # Back to tab 0 (a); then change b while it is parked; back to b must show the change.
  TabFocus $t1 0; Start-Sleep 1
  "switch to tab 0: rows $(Rows $l1) (expect 3)"
  'x' | Set-Content "$t\b\b5.txt"; Remove-Item "$t\b\b1.txt"
  Start-Sleep 1
  TabFocus $t1 1; Start-Sleep 2
  "parked tab b changed (+1 -1): rows $(Rows $l1) (expect 5)"

  # Rapid switching storm.
  for ($i = 0; $i -lt 60; $i++) { TabFocus $t1 ($i % 3) }
  Start-Sleep 1
  TabFocus $t1 2; Start-Sleep 1
  $p.Refresh(); "after 60 switches: alive $(-not $p.HasExited), active $(TabSel $t1), rows $(Rows $l1) (expect 8)"

  $c1 = $p.TotalProcessorTime; Start-Sleep 5; $p.Refresh()
  "idle cpu 5s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms; ws $([math]::Round($p.WorkingSet64/1MB,1)) MB; threads $($p.Threads.Count)"
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited) code $($p.ExitCode)"
  "--- saved session ---"
  Get-Content $ini | Where-Object { $_ -match '^\[(Left|Right)Tabs\]|^(Count|Active|Tab\d)' } | ForEach-Object { $_.Replace($t, '%T') }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
