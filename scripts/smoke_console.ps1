# Console smoke test: the ssh button's menu, a cmd console in a tab (what is typed runs in
# the panel's folder), Ctrl+Tab to the files and back, the end of a program and starting it
# again, ssh to a host that is not there, and the question at exit. Uses target\m4\release;
# files only in %TEMP%\sc-smoke-con. With -Shots <folder> it saves pictures there.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-con'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q", "$t\home\.ssh" | Out-Null
'a' | Set-Content "$t\p\a.txt"
# A home of its own, so that no real server is in the menu.
"Host zz-no-such-host.invalid`n" | Set-Content "$t\home\.ssh\config"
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
Tab0=$t\p

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[ButtonBar]
Show=0
"@ | Set-Content $ini -Encoding utf8

Add-Type -ReferencedAssemblies System.Drawing -Namespace W -Name U -UsingNamespace System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool on);
[DllImport("user32.dll")] public static extern bool GetKeyboardState(byte[] s);
[DllImport("user32.dll")] public static extern bool SetKeyboardState(byte[] s);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
public struct RECT { public int L, T, R, B; }
public static void Shot(IntPtr h, string file) {
  RECT r; GetWindowRect(h, out r);
  using (Bitmap b = new Bitmap(r.R - r.L, r.B - r.T)) {
    using (Graphics g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
    b.Save(file, System.Drawing.Imaging.ImageFormat.Png);
  }
}
// A key with Ctrl held, as far as that window's thread can tell: nothing is typed.
public static void KeyWith(IntPtr h, int vk, int mod) {
  uint pid, tid = GetWindowThreadProcessId(h, out pid), me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  byte[] old = new byte[256], now = new byte[256];
  GetKeyboardState(old); GetKeyboardState(now); now[mod] = 0x80; SetKeyboardState(now);
  SendMessageW(h, 0x100, (IntPtr)vk, IntPtr.Zero);
  SetKeyboardState(old); AttachThreadInput(me, tid, false);
}
'@
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Shot($name) { if ($Shots) { [W.U]::Shot($main, (Join-Path $Shots "$name.png")) } }
function Consoles() { $o = @(); $h = [IntPtr]::Zero; while (($h = [W.U]::FindWindowExW($main, $h, 'RustCommander.Terminal', $N)) -ne [IntPtr]::Zero) { $o += $h }; $o }
function Shown() { @(Consoles | Where-Object { [W.U]::IsWindowVisible($_) }) }
function SendKeys($h, $text) { foreach ($c in $text.ToCharArray()) { [void][W.U]::PostMessageW($h, 0x102, [IntPtr][int]$c, [IntPtr]0) }; Start-Sleep -Milliseconds 400 }
# The ssh button of the left panel, then keys in its menu.
function Menu([int[]]$keys) {
  $x = [int]((2 + ($drives + 1) * 42 + 25) * $s); $y = [int](13 * $s)
  [void][W.U]::PostMessageW($main, 0x201, [IntPtr]1, [IntPtr](($y -shl 16) -bor $x)); Start-Sleep -Milliseconds 700
  foreach ($k in $keys) { [void][W.U]::PostMessageW($main, 0x100, [IntPtr]$k, [IntPtr]0); Start-Sleep -Milliseconds 150 }
  Start-Sleep -Milliseconds 1500
}
function WaitFile($f) { for ($i = 0; $i -lt 50 -and (-not (Test-Path $f) -or (Get-Item $f).Length -eq 0); $i++) { Start-Sleep -Milliseconds 100 }; Start-Sleep -Milliseconds 200; if (Test-Path $f) { "$(Get-Content $f -Raw)".Trim() } else { '(no file)' } }

$oldHome = $env:USERPROFILE; $env:USERPROFILE = "$t\home"
$p = Start-Process $exe -PassThru
$env:USERPROFILE = $oldHome
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $s = [W.U]::GetDpiForWindow($main) / 96
  $drives = @([IO.DriveInfo]::GetDrives()).Count

  # Menu: the host, PowerShell, Command Prompt, Servers.
  Menu 0x28, 0x28, 0x28, 0x0D
  $con = @(Shown)[0]
  Check 'a console shows' @(Shown).Count 1
  Check 'in place of the list' ([W.U]::IsWindowVisible($l1)) 'False'
  SendKeys $con "cd> `"$t\cd.txt`"`r"
  Check 'it runs in the folder of the panel' (WaitFile "$t\cd.txt") "$t\p"
  SendKeys $con "dir`r"; Start-Sleep 1; Shot 'console'
  [W.U]::KeyWith($con, 0x09, 0x11); Start-Sleep -Milliseconds 500
  Check 'Ctrl+Tab: the files' "$([W.U]::IsWindowVisible($l1)) $(@(Shown).Count)" 'True 0'
  [W.U]::KeyWith($l1, 0x09, 0x11); Start-Sleep -Milliseconds 500
  Check 'Ctrl+Tab: the console again' "$([W.U]::IsWindowVisible($l1)) $(@(Shown).Count)" 'False 1'
  SendKeys $con "echo still> `"$t\still.txt`"`r"
  Check 'it went on meanwhile' (WaitFile "$t\still.txt") 'still'
  SendKeys $con "color 2f & powershell -NoProfile -Command `"Write-Host -ForegroundColor Red red -NoNewline; [char]0x2592; [string][char]0x43F`"`r"; Start-Sleep 3; Shot 'colors'
  SendKeys $con "exit`r"; Start-Sleep 2; Shot 'ended'
  SendKeys $con "`r"; Start-Sleep 1
  SendKeys $con "echo again> `"$t\again.txt`"`r"
  Check 'Enter starts it again' (WaitFile "$t\again.txt") 'again'

  # The host: the first item.
  Menu 0x28, 0x27, 0x28, 0x0D
  Start-Sleep 4; Shot 'ssh'
  Check 'ssh has a tab of its own' @(Consoles).Count 2

  # The list of servers (the last item): one with a bad port is refused, then kept.
  Menu 0x26, 0x0D
  $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'SSH Servers')
  Check 'the list of servers opens' ($d -ne [IntPtr]::Zero) 'True'
  function Field($id, $text) { [void][W.U]::SendText([W.U]::GetDlgItem($d, $id), 0x0C, [IntPtr]0, $text) }
  function Push($w, $id) { [void][W.U]::PostMessageW($w, 0x111, [IntPtr]$id, [IntPtr]0); Start-Sleep -Milliseconds 600 }
  Field 610 'Work'; Field 611 '192.0.2.7'; Field 612 'me'; Field 613 'x'
  if ($Shots) { [W.U]::Shot($d, (Join-Path $Shots 'servers.png')) }
  Push $d 1
  $box = [IntPtr]::Zero; $h = [IntPtr]::Zero
  while (($h = [W.U]::FindWindowExW([IntPtr]::Zero, $h, '#32770', 'SSH Servers')) -ne [IntPtr]::Zero) { if ($h -ne $d) { $box = $h } }
  Check 'a bad port is refused' ($box -ne [IntPtr]::Zero) 'True'
  Push $box 2
  Field 613 '2222'; Push $d 1
  $text = Get-Content $ini -Raw -Encoding utf8
  Check 'the server is saved' ($text -match '(?s)\[Servers\].*Name0=Work.*Host0=192\.0\.2\.7.*User0=me.*Port0=2222') 'True'

  # Exit asks while a console runs; No stays, Yes goes.
  function Question() { for ($i = 0; $i -lt 30; $i++) { $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'Rust Commander'); if ($d -ne [IntPtr]::Zero) { return $d }; Start-Sleep -Milliseconds 100 }; [IntPtr]::Zero }
  [void][W.U]::PostMessageW($main, 0x10, [IntPtr]0, [IntPtr]0)
  $d = Question; Check 'exit asks' ($d -ne [IntPtr]::Zero) 'True'
  [void][W.U]::PostMessageW($d, 0x111, [IntPtr]7, [IntPtr]0); Start-Sleep -Milliseconds 500
  Check 'No stays' $p.HasExited 'False'
  [void][W.U]::PostMessageW($main, 0x10, [IntPtr]0, [IntPtr]0)
  $d = Question; [void][W.U]::PostMessageW($d, 0x111, [IntPtr]6, [IntPtr]0)
  Check 'Yes exits' ($p.WaitForExit(6000)) 'True'
  $saved = Get-Content $ini -Encoding utf8 | Where-Object { $_ -match '^Count=' } | Select-Object -First 1
  Check 'the consoles are not saved as tabs' "$(Get-Content $ini -Raw)".Contains('Tab1=') 'False'
} finally {
  if (-not $p.HasExited) { $p.Kill() }
  Start-Sleep -Milliseconds 300
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
