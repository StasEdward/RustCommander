# Folder-size sorting: sorted by Size (Ctrl+F6), Alt+Shift+Enter computes every folder's
# size and the folders are then ordered by it (largest first), above the files.
# Uses target\m4\release; files only in %TEMP%.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class DS {
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
 [DllImport("user32.dll")] static extern bool GetKeyboardState(byte[] s);
 [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] s);
 [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
 // Alt+Shift+<vk> to `target`: Shift in the key state its thread sees, Alt in the message.
 public static void AltShiftKey(IntPtr target, int vk) {
  uint pid; uint tid = GetWindowThreadProcessId(target, out pid); uint me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  var s = new byte[256]; GetKeyboardState(s); s[0x10] = 0x80; s[0xA0] = 0x80; SetKeyboardState(s);
  PostMessageW(target, 0x104, (IntPtr)vk, (IntPtr)(1 << 29));
  System.Threading.Thread.Sleep(400);
  s[0x10] = 0; s[0xA0] = 0; SetKeyboardState(s);
  AttachThreadInput(me, tid, false);
 }
}
'@

$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-dirsort'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p\aaa", "$t\p\bbb", "$t\p\ccc", "$t\d" | Out-Null
# Alphabetical order differs from size order: bbb > ccc > aaa.
[IO.File]::WriteAllBytes("$t\p\aaa\f.bin", (New-Object byte[] 1000))
[IO.File]::WriteAllBytes("$t\p\bbb\f.bin", (New-Object byte[] 100000))
[IO.File]::WriteAllBytes("$t\p\ccc\f.bin", (New-Object byte[] 10000))
[IO.File]::WriteAllText("$t\p\z.txt", 'z')
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
[IO.File]::WriteAllText($ini, "[Theme]`r`nMode=dark`r`n`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\p`r`n`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\d`r`n")

$script:fails = 0
function Check($ok, $what) { if ($ok) { "PASS: $what" } else { "FAIL: $what"; $script:fails++ } }
function Key($list, $vk) { [void][DS]::PostMessageW($list, 0x100, [IntPtr]$vk, [IntPtr]0) }
function Rows($list) { [int][DS]::SendMessageW($list, 0x1004, [IntPtr]0, [IntPtr]0) }
# Names of rows 1..n in display order: cursor on each row, Copy names (menu command 1010).
function Order($main, $list, $n) {
  $names = @()
  for ($r = 1; $r -le $n; $r++) {
    Key $list 0x24; for ($i = 0; $i -lt $r; $i++) { Key $list 0x28 }
    Start-Sleep -Milliseconds 200
    # Copied when the clipboard differs from before (consecutive rows differ). The app's
    # copy fails while this script holds the clipboard: ask again.
    $prev = $null
    try { $prev = "$(Get-Clipboard -Raw)".Trim() } catch { }
    $got = $prev
    for ($try = 0; $try -lt 5 -and $got -eq $prev; $try++) {
      [void][DS]::PostMessageW($main, 0x111, [IntPtr]1010, [IntPtr]0)
      for ($w = 0; $w -lt 10 -and $got -eq $prev; $w++) {
        Start-Sleep -Milliseconds 100
        try { $got = "$(Get-Clipboard -Raw)".Trim() } catch { }
      }
    }
    $names += $got
  }
  $names -join ','
}

$p = $null
try {
  $p = Start-Process $exe -PassThru
  for ($i = 0; $i -lt 50 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 100; $p.Refresh() }
  Start-Sleep -Milliseconds 1200
  $main = $p.MainWindowHandle
  $list = [DS]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $null)
  Check ((Rows $list) -eq 5) "rows: .. aaa bbb ccc z.txt ($(Rows $list))"

  # Ctrl+F6: by size, largest first; folder sizes unknown, so folders stay by name.
  [void][DS]::PostMessageW($main, 0x111, [IntPtr]1024, [IntPtr]0)   # Cmd::SortSize
  Start-Sleep -Milliseconds 400
  $before = Order $main $list 4
  Check ($before -eq 'aaa,bbb,ccc,z.txt') "by size before Alt+Shift+Enter: $before"

  # Alt+Shift+Enter: every folder's size, then the folders by size.
  [DS]::AltShiftKey($list, 0x0D)
  Start-Sleep -Milliseconds 1500
  $after = Order $main $list 4
  Check ($after -eq 'bbb,ccc,aaa,z.txt') "by size after Alt+Shift+Enter: $after (expect bbb,ccc,aaa,z.txt)"

  [void]$p.CloseMainWindow(); [void]$p.WaitForExit(5000)
}
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:fails -eq 0) { 'smoke_dirsort: all passed' } else { "smoke_dirsort: $($script:fails) FAILED" }
