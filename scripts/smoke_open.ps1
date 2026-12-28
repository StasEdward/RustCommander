# Opening files with a double click, from the command line and with a button: a file marked as downloaded from the internet must make
# Windows ask, not do nothing (it cancels such a start silently when it may show no windows),
# and one without the mark just opens. The .msi files are text, so nothing can be installed.
# Uses target\m4\release; files only in %TEMP%\sc-smoke-open. Do not answer the windows that
# appear: the script closes them.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-open'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
foreach ($n in 'a_marked', 'b_plain') { "not an installer $([guid]::NewGuid())" | Set-Content "$t\p\$n.msi" }
"[ZoneTransfer]`r`nZoneId=3" | Set-Content -LiteralPath "$t\p\a_marked.msi" -Stream Zone.Identifier
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[LeftTabs]
Count=1
Active=0
Tab0=$t\p
Tab0Cursor=a_marked.msi

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[ButtonBar]
Show=1
Count=1
Cmd0=$t\p\a_marked.msi
"@ | Set-Content $ini -Encoding utf8

Add-Type -TypeDefinition @"
using System; using System.Text; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class U {
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  delegate bool Each(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(Each e, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  // Visible top-level windows with a title: handle|process id|title.
  public static string[] Windows() {
    var r = new List<string>();
    EnumWindows(delegate(IntPtr h, IntPtr l) {
      var s = new StringBuilder(200); uint p; GetWindowThreadProcessId(h, out p);
      if (IsWindowVisible(h) && GetWindowTextW(h, s, 200) > 0) r.Add(h + "|" + p + "|" + s);
      return true;
    }, IntPtr.Zero);
    return r.ToArray();
  }
}
"@
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
# A double click on the name in row $row (0 is ..), 24 pixels of header above.
function DoubleClick($row) {
  $lp = [IntPtr](([int]((24 + 19 * $row + 9) * $dpi / 96) -shl 16) -bor [int](40 * $dpi / 96))
  foreach ($m in @(0x201, 1), @(0x202, 0), @(0x203, 1), @(0x202, 0)) { [void][U]::PostMessageW($l1, $m[0], [IntPtr]$m[1], $lp) }
}
# The windows that were not in $before, of the app started here (never of another one that is
# running) and of the processes $names, waiting up to $seconds for one.
function NewWindows($before, $names, $seconds) {
  $until = (Get-Date).AddSeconds($seconds)
  $old = @($before | ForEach-Object { ($_ -split '\|')[0] })
  do {
    Start-Sleep -Milliseconds 100
    $new = @(foreach ($w in [U]::Windows()) {
      $h, $id, $title = $w -split '\|', 3
      $name = (Get-Process -Id $id -ErrorAction SilentlyContinue).Name
      if ($old -notcontains $h -and ([int]$id -eq $p.Id -or $names -contains $name)) { [pscustomobject]@{ Handle = [IntPtr][long]$h; Name = $name; Title = $title } }
    })
  } while (-not $new.Count -and (Get-Date) -lt $until)
  $new
}
# The installers started on the files here: their message does not close when asked to.
function StopInstallers() {
  Get-CimInstance Win32_Process -Filter "Name='msiexec.exe'" | Where-Object { "$($_.CommandLine)".Contains("$t\") } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}
function CloseAll($windows) { foreach ($w in $windows) { [void][U]::PostMessageW($w.Handle, 0x10, [IntPtr]0, [IntPtr]0) } }

# $start opens the marked file: Windows must ask, and a refusal must be the end of it.
function Asks($how, $start) {
  $before = [U]::Windows()
  & $start
  $w = @(NewWindows $before @('CHXSmartScreen', 'smartscreen') 8)
  Check "a downloaded file, $how`: Windows asks" ($w.Count -gt 0) 'True'
  $w | ForEach-Object { "      [$($_.Name)] $($_.Title)" }
  $asked = [U]::Windows()
  CloseAll $w
  $more = @(NewWindows $asked @('msiexec', 'cmd', 'WindowsTerminal') 2)
  Check 'refusing is no error, and nothing starts' "$($more.Title)" ''
  CloseAll @($more | Where-Object { $_.Name -eq 'RustCommander' })
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $dpi = [U]::GetDpiForWindow($main)
  $bar = [U]::FindWindowExW($main, [IntPtr]::Zero, 'RustCommander.ButtonBar', $N)
  $combo = [U]::FindWindowExW($main, [IntPtr]::Zero, 'ComboBox', $N)
  $line = [U]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $N)
  if ($bar -eq [IntPtr]::Zero -or $line -eq [IntPtr]::Zero) { throw 'no button bar or command line' }

  $before = [U]::Windows()
  DoubleClick 2
  $w = @(NewWindows $before @('msiexec') 8)
  Check 'a file without the mark opens in its program' "$($w[0].Name)" 'msiexec'
  StopInstallers; Start-Sleep -Milliseconds 700

  Asks 'a double click' { DoubleClick 1 }
  Asks 'the command line' {
    [void][U]::SendText($line, 0x0C, [IntPtr]0, '.\a_marked.msi')
    [void][U]::PostMessageW($line, 0x100, [IntPtr]0x0D, [IntPtr]0)
  }
  Asks 'a button' {
    $lp = [IntPtr](([int](14 * $dpi / 96) -shl 16) -bor [int](16 * $dpi / 96))
    foreach ($m in 0x201, 0x202) { [void][U]::PostMessageW($bar, $m, [IntPtr]1, $lp) }
  }
  Check 'still running' $p.HasExited 'False'
} finally {
  if ($p -and -not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  StopInstallers; Start-Sleep -Milliseconds 300
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
