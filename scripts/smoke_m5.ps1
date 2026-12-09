# M5 smoke test: F3 viewer (text, hex toggle, snapshot of a file open for writing, empty
# file), F3 on a folder (size calculation), settings saved on exit. Uses target\m4\release
# so a running copy in target\release is untouched. Files only in %TEMP%\sc-smoke-m5.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-m5'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p\d1\sub", "$t\p\d2", "$t\q" | Out-Null
[IO.File]::WriteAllBytes("$t\p\d1\x.bin", (New-Object byte[] 1000))
[IO.File]::WriteAllBytes("$t\p\d1\sub\y.bin", (New-Object byte[] 234))
(1..5000 | ForEach-Object { "line $_ `tTAB" }) | Set-Content "$t\p\a.txt"
[IO.File]::WriteAllBytes("$t\p\bin.dat", [byte[]](0..255))
New-Item -ItemType File "$t\p\empty.txt" | Out-Null
'log line' | Set-Content "$t\p\locked.log"
[IO.File]::WriteAllText("$t\p\u16.txt", "utf16 text`r`nsecond", [Text.Encoding]::Unicode)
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
"@ | Set-Content $ini

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, System.Text.StringBuilder s, int n);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
'@
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function Key($h, $vk) { [void][W.U]::PostMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]0) }
function GoRow($l, $n) { Key $l 0x24; for ($i = 0; $i -lt $n; $i++) { Key $l 0x28 }; Start-Sleep -Milliseconds 300 }
function Viewer() {
  for ($i = 0; $i -lt 30; $i++) { $v = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, 'RustCommander.Viewer', [NullString]::Value); if ($v -ne [IntPtr]::Zero) { return $v }; Start-Sleep -Milliseconds 100 }
  return [IntPtr]::Zero
}
function Title($h) { $sb = New-Object Text.StringBuilder 512; [void][W.U]::GetWindowTextW($h, $sb, 512); $sb.ToString().Replace($t, '%T') }

$writer = $null
$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  "left rows: $(Rows $l1) (expect 8: .. d1 d2 a.txt bin.dat empty.txt locked.log u16.txt)"

  # F3 on a.txt (row 3): viewer opens; H toggles hex; Esc closes.
  GoRow $l1 3; Key $l1 0x72
  $v = Viewer; "viewer a.txt: open=$($v -ne [IntPtr]::Zero) title='$(Title $v)'"
  Key $v 0x48; Key $v 0x23; Key $v 0x48; Start-Sleep -Milliseconds 300
  "viewer alive after H/End/H: $([W.U]::IsWindow($v))"
  Key $v 0x1B; Start-Sleep -Milliseconds 500
  "viewer closed by Esc: $(-not [W.U]::IsWindow($v))"

  # F3 on a file another process has open for writing: snapshot path.
  $writer = [IO.File]::Open("$t\p\locked.log", 'Open', 'ReadWrite', 'ReadWrite')
  GoRow $l1 6; Key $l1 0x72
  $v = Viewer; "viewer of file open for writing: open=$($v -ne [IntPtr]::Zero)"
  if ($v -ne [IntPtr]::Zero) { Key $v 0x1B; Start-Sleep -Milliseconds 500 }
  $writer.Close(); $writer = $null

  # Empty file, binary file, UTF-16 file.
  foreach ($r in 5, 4, 7) {
    GoRow $l1 $r; Key $l1 0x72
    $v = Viewer; "viewer row $r : open=$($v -ne [IntPtr]::Zero) title='$(Title $v)'"
    if ($v -ne [IntPtr]::Zero) { Key $v 0x1B; Start-Sleep -Milliseconds 400 }
  }

  # F3 on folder d1 (row 1): background size calculation, must not crash.
  GoRow $l1 1; Key $l1 0x72; Start-Sleep 1
  $p.Refresh(); "after F3 on folder: alive $(-not $p.HasExited); no viewer opened: $((Viewer) -eq [IntPtr]::Zero)"

  $c1 = $p.TotalProcessorTime; Start-Sleep 5; $p.Refresh()
  "idle cpu 5s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms; ws $([math]::Round($p.WorkingSet64/1MB,1)) MB"
} finally {
  if ($writer) { $writer.Close() }
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited) code $($p.ExitCode)"
  "saved [Tools]: $((Get-Content $ini | Select-String '^Editor=') -join ' ')"
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
