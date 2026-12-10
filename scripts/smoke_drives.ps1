# Drive bar / info bar smoke test: ".." and "\" buttons of the info bar, drive buttons
# (current drive -> root; other drive and back -> last folder on that drive), Go Back.
# Clicks are posted mouse messages at computed positions. Read-only outside
# %TEMP%\sc-smoke-drives. Uses target\m4\release.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-drives'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p\sub1", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'b' | Set-Content "$t\p\sub1\b.txt"
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=dark
UndocumentedDarkMode=1

[LeftTabs]
Count=1
Active=0
Tab0=$t\p\sub1

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[ButtonBar]
Show=0
"@ | Set-Content $ini

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
public struct RECT { public int L, T, R, B; }
'@
$N = [NullString]::Value
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function ClickAt($main, $x, $y) {
  $lp = [IntPtr](([int]$y -shl 16) -bor [int]$x)
  [void][W.U]::PostMessageW($main, 0x200, [IntPtr]0, $lp)
  [void][W.U]::PostMessageW($main, 0x201, [IntPtr]1, $lp)
  [void][W.U]::PostMessageW($main, 0x202, [IntPtr]0, $lp)
  Start-Sleep -Milliseconds 700
}
$drives = @([IO.DriveInfo]::GetDrives() | ForEach-Object { $_.Name.Substring(0, 1).ToUpper() })
$tempDrive = $t.Substring(0, 1).ToUpper()

$errFile = Join-Path $env:TEMP 'sc-smoke-drives-err.txt'
$env:RUST_BACKTRACE = '1'
$p = Start-Process $exe -PassThru -RedirectStandardError $errFile
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $r = New-Object W.U+RECT; [void][W.U]::GetClientRect($main, [ref]$r)
  $s = [W.U]::GetDpiForWindow($main) / 96.0
  $leftW = [int](($r.R - [math]::Round(5 * $s)) / 2)
  $infoY = [int](26 * $s + 11 * $s)
  $driveY = [int](13 * $s)
  function DriveX($i) { [int]((2 + $i * 42 + 20) * $s) }
  "drives: $($drives -join ','); temp on $tempDrive"
  "main $main list $l1; start rows: $(Rows $l1) (expect 2: .. b.txt)"

  ClickAt $main ($leftW - 12 * $s) $infoY; "'..' button -> rows $(Rows $l1) (expect 3: .. sub1 a.txt)"
  ClickAt $main ($leftW - 36 * $s) $infoY; $rootRows = Rows $l1; "'\' button -> rows $rootRows (root of $tempDrive)"
  [void][W.U]::PostMessageW($main, 0x111, [IntPtr]1013, [IntPtr]0); Start-Sleep -Milliseconds 700
  "Go Back -> rows $(Rows $l1) (expect 3)"

  $ti = [array]::IndexOf($drives, $tempDrive)
  ClickAt $main (DriveX $ti) $driveY; "current drive button -> rows $(Rows $l1) (expect ${rootRows}, root)"
  [void][W.U]::PostMessageW($main, 0x111, [IntPtr]1013, [IntPtr]0); Start-Sleep -Milliseconds 700
  $other = $drives | Where-Object { $_ -ne $tempDrive -and (New-Object IO.DriveInfo $_).IsReady } | Select-Object -First 1
  if ($other) {
    $oi = [array]::IndexOf($drives, $other)
    ClickAt $main (DriveX $oi) $driveY; "drive $other button -> rows $(Rows $l1)"
    ClickAt $main (DriveX $ti) $driveY; "drive $tempDrive button -> rows $(Rows $l1) (expect 3, last folder on ${tempDrive})"
  } else { "no second ready drive: skipped" }

  # Hover over the bars must not crash.
  for ($x = 5; $x -lt $leftW; $x += 20) { [void][W.U]::PostMessageW($main, 0x200, [IntPtr]0, [IntPtr](($driveY -shl 16) -bor $x)) }
  Start-Sleep -Milliseconds 300
  $c1 = $p.TotalProcessorTime; Start-Sleep 3; $p.Refresh()
  "alive $(-not $p.HasExited); idle cpu 3s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms; threads $($p.Threads.Count)"
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited) code $($p.ExitCode)"
  Get-Content $errFile -ErrorAction SilentlyContinue | Select-Object -First 20
  Remove-Item $errFile -ErrorAction SilentlyContinue
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini restored; temp folder removed"
}
