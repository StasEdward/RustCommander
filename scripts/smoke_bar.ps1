# Bottom bar smoke test: command line history loaded from the INI, cd via the command
# line (Enter in the edit box and Enter in the panel), program start in the panel folder,
# cmd.exe fallback for internal commands, F3 View button, Alt+F4 Exit button, history
# saved and loaded again. Uses target\m4\release; files only in %TEMP%\sc-smoke-bar.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-bar'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p\sub1", "$t\q" | Out-Null
(1..50 | ForEach-Object { "line $_" }) | Set-Content "$t\p\a.txt"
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
Tab0=$t\p

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[CommandHistory]
Count=2
Cmd0=echo old
Cmd1=cd ..
"@ | Set-Content $ini

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendSb(IntPtr h, uint m, IntPtr w, System.Text.StringBuilder l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
public struct RECT { public int L, T, R, B; }
'@
$N = [NullString]::Value
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function Key($h, $vk) { [void][W.U]::PostMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]0) }
function ComboCount($c) { [int][W.U]::SendMessageW($c, 0x146, [IntPtr]0, [IntPtr]0) }
function ComboItem($c, $i) { $sb = New-Object Text.StringBuilder 1024; [void][W.U]::SendSb($c, 0x148, [IntPtr]$i, $sb); $sb.ToString() }
function SetCmd($c, $text) { [void][W.U]::SendText($c, 0x0C, [IntPtr]0, $text) }
function Click($main, $index) {
  $r = New-Object W.U+RECT; [void][W.U]::GetClientRect($main, [ref]$r)
  $dpi = [W.U]::GetDpiForWindow($main)
  $x = [int](($r.R * (2 * $index + 1)) / 18)
  $y = $r.B - [int](13 * $dpi / 96)
  $lp = [IntPtr](($y -shl 16) -bor $x)
  [void][W.U]::PostMessageW($main, 0x200, [IntPtr]0, $lp)
  [void][W.U]::PostMessageW($main, 0x201, [IntPtr]1, $lp)
  [void][W.U]::PostMessageW($main, 0x202, [IntPtr]0, $lp)
}
function Viewer() {
  for ($i = 0; $i -lt 30; $i++) { $v = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, 'RustCommander.Viewer', $N); if ($v -ne [IntPtr]::Zero) { return $v }; Start-Sleep -Milliseconds 100 }
  return [IntPtr]::Zero
}
function Start-App() {
  $p = Start-Process $exe -PassThru
  Start-Sleep 2; $p.Refresh()
  $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $combo = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'ComboBox', $N)
  $edit = [W.U]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $N)
  return @($p, $main, $l1, $combo, $edit)
}

$p = $null
$started = Get-Date
try {
  $p, $main, $l1, $combo, $edit = Start-App
  "combo found: $($combo -ne [IntPtr]::Zero); edit found: $($edit -ne [IntPtr]::Zero)"
  "history loaded: $(ComboCount $combo) items (expect 2), first '$(ComboItem $combo 0)'"
  "left rows: $(Rows $l1) (expect 3: .. sub1 a.txt)"

  # cd typed in the command line + Enter in the edit box.
  SetCmd $combo 'cd sub1'; Key $edit 0x0D; Start-Sleep -Milliseconds 700
  "after 'cd sub1': rows $(Rows $l1) (expect 1); history $(ComboCount $combo) (expect 3), first '$(ComboItem $combo 0)'"
  # Enter in the panel runs the command line when it has text (cursor on '..').
  SetCmd $combo 'cd ..'; Key $l1 0x24; Key $l1 0x0D; Start-Sleep -Milliseconds 700
  "after 'cd ..' via panel Enter: rows $(Rows $l1) (expect 3); history $(ComboCount $combo) (expect 3: deduplicated)"
  # Invalid cd target: error in the footer, no crash.
  SetCmd $combo 'cd \\nosuchserver'; Key $edit 0x0D; Start-Sleep -Milliseconds 400
  $p.Refresh(); "after invalid cd: alive $(-not $p.HasExited); rows $(Rows $l1) (expect 3)"

  # A program started in the panel folder.
  SetCmd $combo 'cmd /c echo sc> sc_smoke_out.txt'; Key $edit 0x0D
  for ($i = 0; $i -lt 30 -and -not (Test-Path "$t\p\sc_smoke_out.txt"); $i++) { Start-Sleep -Milliseconds 200 }
  "program ran in panel folder: $(Test-Path "$t\p\sc_smoke_out.txt")"
  # Internal command: falls back to cmd.exe /K (console stays open; closed below).
  SetCmd $combo 'echo sc> sc_smoke_internal.txt'; Key $edit 0x0D
  for ($i = 0; $i -lt 30 -and -not (Test-Path "$t\p\sc_smoke_internal.txt"); $i++) { Start-Sleep -Milliseconds 200 }
  "internal command via cmd.exe fallback: $(Test-Path "$t\p\sc_smoke_internal.txt")"
  Get-CimInstance Win32_Process -Filter "Name='cmd.exe'" | Where-Object { $_.CommandLine -like '*sc_smoke_internal*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue; "closed our cmd.exe console (pid $($_.ProcessId))" }

  # F3 View button on a.txt.
  Start-Sleep -Milliseconds 500
  Key $l1 0x24; Key $l1 0x28; Key $l1 0x28; Start-Sleep -Milliseconds 300
  Click $main 0
  $v = Viewer; "F3 View button opened viewer: $($v -ne [IntPtr]::Zero)"
  if ($v -ne [IntPtr]::Zero) { Key $v 0x1B; Start-Sleep -Milliseconds 400 }

  # Alt+F4 Exit button: closes and saves the INI.
  Click $main 8
  for ($i = 0; $i -lt 30 -and -not $p.HasExited; $i++) { Start-Sleep -Milliseconds 200; $p.Refresh() }
  "Exit button closed app: $($p.HasExited) code $($p.ExitCode)"
  "saved history: $((Get-Content $ini | Select-String '^(Count|Cmd\d+)=' | Select-Object -Last 7) -join ' | ')"

  # Restart: the history is there again.
  $p, $main, $l1, $combo, $edit = Start-App
  "after restart: history $(ComboCount $combo) items, first '$(ComboItem $combo 0)'"
  $c1 = $p.TotalProcessorTime; Start-Sleep 3; $p.Refresh()
  "idle cpu 3s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms"
} finally {
  if ($p -and -not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  if ($p) { $p.Refresh(); "exited: $($p.HasExited)" }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
