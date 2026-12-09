# M2 smoke test: works only inside %TEMP%\sc-smoke-m2. Restores the user's INI afterwards.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\release\RustCommander.exe"
$ini = "$root\target\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-m2'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\left", "$t\right" | Out-Null
'hello' | Set-Content "$t\left\a.txt"
'world' | Set-Content "$t\left\b.txt"
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
$hadIni = Test-Path $ini
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=system
UndocumentedDarkMode=1

[Panels]
LeftPath=$t\left
RightPath=$t\right
"@ | Set-Content $ini

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
'@
function Count($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }  # LVM_GETITEMCOUNT
function Key($l, $vk) { [void][W.U]::PostMessageW($l, 0x100, [IntPtr]$vk, [IntPtr]0) }
function WaitDialog($title) {
  for ($i = 0; $i -lt 50; $i++) { $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', $title); if ($d -ne [IntPtr]::Zero) { return $d }; Start-Sleep -Milliseconds 100 }
  throw "dialog '$title' did not appear"
}
$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  $l2 = [W.U]::FindWindowExW($main, $l1, 'SysListView32', $null)
  "left rows: $(Count $l1) (expect 3: .. a b), right rows: $(Count $l2) (expect 1: ..)"

  # F5: copy a.txt (cursor row 1) to the right panel, confirm the dialog with its default target.
  Key $l1 0x24; Key $l1 0x28; Key $l1 0x74
  $d = WaitDialog 'Copy'; [void][W.U]::PostMessageW($d, 0x111, [IntPtr]1, [IntPtr]0)
  Start-Sleep 2
  "F5 copy: right has a.txt = $(Test-Path "$t\right\a.txt"); right rows now $(Count $l2) (expect 2)"

  # F7: new folder 'NewDir' in the left panel.
  Key $l1 0x76
  $d = WaitDialog 'New folder'; $e = [W.U]::GetDlgItem($d, 100)
  [void][W.U]::SendMessageW($e, 0x000C, [IntPtr]0, 'NewDir')
  [void][W.U]::PostMessageW($d, 0x111, [IntPtr]1, [IntPtr]0)
  Start-Sleep 2
  "F7 mkdir: exists = $(Test-Path "$t\left\NewDir" -PathType Container); left rows now $(Count $l1) (expect 4)"

  # Watcher: external changes show up without any key press.
  1..5 | ForEach-Object { "x" | Set-Content "$t\left\ext$_.txt" }
  Start-Sleep 2
  "watcher add: left rows now $(Count $l1) (expect 9)"
  Remove-Item "$t\left\ext*.txt"
  Start-Sleep 2
  "watcher remove: left rows now $(Count $l1) (expect 4)"

  # Shown folder deleted externally: the right panel should climb to its parent.
  Remove-Item "$t\right" -Recurse -Force
  Start-Sleep 3
  "right folder deleted: right rows now $(Count $l2) (parent sc-smoke-m2 has: .. left = 2)"

  $p.Refresh(); "alive: $(-not $p.HasExited)"
  $c1 = $p.TotalProcessorTime; Start-Sleep 5; $p.Refresh()
  "idle cpu 5s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms; ws $([math]::Round($p.WorkingSet64/1MB,1)) MB; threads $($p.Threads.Count)"
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited) code $($p.ExitCode)"
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
