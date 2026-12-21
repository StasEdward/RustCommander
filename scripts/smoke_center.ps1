# Dialog placement smoke test: every dialog and message box opens in the middle of the main
# window, not of the screen. The main window is put off the middle of the monitor first, so
# the two differ. Checked: the configuration window, the F5 copy dialog, the F7 new folder
# dialog and the About box (a Windows message box). Uses target\m4\release; files only in
# %TEMP%\sc-smoke-center.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-center'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[LeftTabs]
Count=1
Active=0
Tab0=$t\p
Tab0Cursor=a.txt

[RightTabs]
Count=1
Active=0
Tab0=$t\q
"@ | Set-Content $ini -Encoding utf8

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int height, bool repaint);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
public struct RECT { public int L, T, R, B; }
'@
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
# The first visible dialog of the app, whatever its title.
function Dialog() {
  for ($i = 0; $i -lt 30; $i++) {
    $d = [IntPtr]::Zero
    while (($d = [W.U]::FindWindowExW([IntPtr]::Zero, $d, '#32770', $N)) -ne [IntPtr]::Zero) {
      [uint32]$owner = 0; [void][W.U]::GetWindowThreadProcessId($d, [ref]$owner)
      if ($owner -eq $p.Id -and [W.U]::IsWindowVisible($d)) { Start-Sleep -Milliseconds 400; return $d }
    }
    Start-Sleep -Milliseconds 100
  }
  throw 'no dialog came up'
}
function Middle($h) { $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($h, [ref]$r); @((($r.L + $r.R) / 2), (($r.T + $r.B) / 2)) }
# How far the middle of the dialog is from the middle of the main window, in pixels.
function Off($d) { $a = Middle $main; $b = Middle $d; [Math]::Max([Math]::Abs($a[0] - $b[0]), [Math]::Abs($a[1] - $b[1])) }
function Key($h, $vk) { [void][W.U]::PostMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]1); [void][W.U]::PostMessageW($h, 0x101, [IntPtr]$vk, [IntPtr]0xC0000001) }
function Gone($d) { for ($i = 0; $i -lt 20 -and [W.U]::IsWindow($d); $i++) { Start-Sleep -Milliseconds 100 } }
function Centered($what, $open, $close) {
  & $open; $d = Dialog
  Check "$what`: in the middle of the main window" ((Off $d) -le 1) 'True'
  & $close $d; Gone $d
}

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  # Off the middle of the monitor, and well inside it.
  [void][W.U]::ShowWindow($main, 1); [void][W.U]::MoveWindow($main, 40, 30, 900, 560, $true); Start-Sleep -Milliseconds 500
  $cancel = { param($d) [void][W.U]::PostMessageW($d, 0x111, [IntPtr]2, [IntPtr]0) }
  $shut = { param($d) [void][W.U]::PostMessageW($d, 0x10, [IntPtr]0, [IntPtr]0) }

  Centered 'Configuration' { [void][W.U]::PostMessageW($main, 0x111, [IntPtr]1028, [IntPtr]0) } $cancel
  Centered 'F5 copy' { Key $l1 0x74 } $cancel
  Centered 'F7 new folder' { Key $l1 0x76 } $cancel
  Centered 'About, a message box' { Key $l1 0x70 } $shut

  # Moved, the main window takes the next dialog with it.
  [void][W.U]::MoveWindow($main, 300, 200, 900, 560, $true); Start-Sleep -Milliseconds 500
  Centered 'Configuration after a move' { [void][W.U]::PostMessageW($main, 0x111, [IntPtr]1028, [IntPtr]0) } $cancel
  Centered 'About after a move' { Key $l1 0x70 } $shut
  Check 'still running' $p.HasExited 'False'
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
