# Console tabs smoke test: the buttons of the button bar while a console is the active tab
# (one that has a folder, and one opened from a server's panel, which has none), and closing
# consoles and files: the x of the tab, Ctrl+Shift+W, the last tab of a panel. Uses target\m4\release;
# files only in %TEMP%\sc-smoke-ctab. With -Shots <folder> it saves pictures there.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-ctab'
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
Tab0=zz-no-such-host.invalid:/srv

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[ButtonBar]
Show=1
Count=2
Cmd0=cd $t\p
Cmd1=cmd.exe
Param1=/c echo [%P%N]>> "$t\out.txt"
Run1=minimized
"@ | Set-Content $ini -Encoding utf8

Add-Type -ReferencedAssemblies System.Drawing -Namespace W -Name U -UsingNamespace System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, uint pid);
[DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, IntPtr n, uint t, uint f);
[DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, IntPtr n, uint t);
[DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, out RECT r, IntPtr n, out IntPtr got);
[DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
// The rectangle of tab "i": the control fills it in memory of its own process.
public static RECT TabRect(IntPtr tabs, int i) {
  uint pid; GetWindowThreadProcessId(tabs, out pid);
  RECT r = new RECT(); IntPtr got, p = OpenProcess(0x38, false, pid), a = VirtualAllocEx(p, IntPtr.Zero, (IntPtr)16, 0x3000, 4);
  if (SendMessageW(tabs, 0x130A, (IntPtr)i, a) != IntPtr.Zero) ReadProcessMemory(p, a, out r, (IntPtr)16, out got);
  VirtualFreeEx(p, a, IntPtr.Zero, 0x8000); CloseHandle(p); return r;
}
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
public static void KeyWith(IntPtr h, int vk, int mod) { KeyWith2(h, vk, mod, mod); }
public static void KeyWith2(IntPtr h, int vk, int mod, int mod2) {
  uint pid, tid = GetWindowThreadProcessId(h, out pid), me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  byte[] old = new byte[256], now = new byte[256];
  GetKeyboardState(old); GetKeyboardState(now); now[mod] = now[mod2] = 0x80; SetKeyboardState(now);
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
function Mouse($h, $msg, $x, $y) { [void][W.U]::PostMessageW($h, $msg, [IntPtr]1, [IntPtr](([int]$y -shl 16) -bor [int]$x)) }
# Command Prompt in the menu of the ssh button of a panel.
function Cmd($side) {
  $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($strips[$side], [ref]$r)
  $m = New-Object W.U+RECT; [void][W.U]::GetWindowRect($main, [ref]$m)
  $l = New-Object W.U+RECT; [void][W.U]::GetWindowRect($strips[0], [ref]$l)
  $x = ($r.L - $l.L) + (2 + ($drives + 1) * 42 + 25) * $s; $y = (28 + 13) * $s
  Mouse $main 0x201 $x $y; Start-Sleep -Milliseconds 700
  foreach ($k in 0x28, 0x28, 0x28, 0x0D) { [void][W.U]::PostMessageW($main, 0x100, [IntPtr]$k, [IntPtr]0); Start-Sleep -Milliseconds 150 }
  Start-Sleep -Milliseconds 1800
}
function Button($i) { $x = (15 + 28 * $i) * $s; foreach ($m in 0x201, 0x202) { Mouse $bar $m $x (14 * $s) }; Start-Sleep -Milliseconds 1500 }
# The x of tab $i, and Yes to the question whether to end the console.
function CloseX($side, $i) {
  $r = [W.U]::TabRect($strips[$side], $i); $x = $r.R - 13 * $s; $y = ($r.T + $r.B) / 2
  Mouse $strips[$side] 0x200 $x $y; Mouse $strips[$side] 0x201 $x $y; Mouse $strips[$side] 0x202 $x $y
}
function Answer($id) { for ($i = 0; $i -lt 30; $i++) { $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'Rust Commander'); if ($d -ne [IntPtr]::Zero) { Start-Sleep -Milliseconds 200; [void][W.U]::PostMessageW($d, 0x111, [IntPtr]$id, [IntPtr]0); Start-Sleep -Milliseconds 700; return $true }; Start-Sleep -Milliseconds 100 }; $false }
function Tabs($side) { [int][W.U]::SendMessageW($strips[$side], 0x1304, [IntPtr]0, [IntPtr]0) }
function WaitFile($f) { for ($i = 0; $i -lt 50 -and (-not (Test-Path $f) -or (Get-Item $f).Length -eq 0); $i++) { Start-Sleep -Milliseconds 100 }; Start-Sleep -Milliseconds 200; if (Test-Path $f) { "$(Get-Content $f -Raw)".Trim() } else { '(no file)' } }

$oldHome = $env:USERPROFILE; $env:USERPROFILE = "$t\home"
$p = Start-Process $exe -PassThru
$env:USERPROFILE = $oldHome
try {
  Start-Sleep 3; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $s = [W.U]::GetDpiForWindow($main) / 96
  $drives = @([IO.DriveInfo]::GetDrives()).Count

  $l2 = [W.U]::FindWindowExW($main, $l1, 'SysListView32', $N)
  $bar = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'RustCommander.ButtonBar', $N)
  $t1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysTabControl32', $N)
  $strips = @($t1, [W.U]::FindWindowExW($main, $t1, 'SysTabControl32', $N))

  # A console of a folder.
  Cmd 1
  Check 'a console of a folder' @(Shown).Count 1
  Button 1
  Check 'a program starts' (WaitFile "$t\out.txt") "[$t\q\]"
  Button 0
  Check 'a folder opens in a tab with files' "$([W.U]::IsWindowVisible($l2)) $(@(Shown).Count)" 'True 0'
  [W.U]::KeyWith($l2, 0x09, 0x11); Start-Sleep -Milliseconds 500
  Check 'the console is still there' @(Shown).Count 1
  Shot 'close-x'
  CloseX 1 1; Check 'the x asks' (Answer 7) 'True'
  Check 'No keeps it' @(Consoles).Count 1
  CloseX 1 1; [void](Answer 6)
  Check 'Yes closes it' "$(@(Consoles).Count) $(Tabs 1) $([W.U]::IsWindowVisible($l2))" '0 1 True'

  # A console without one: the left panel shows a server.
  Cmd 0
  Check 'a console on a panel of a server' @(Shown).Count 1
  Remove-Item "$t\out.txt"; Button 1
  Check 'a program starts there too' (WaitFile "$t\out.txt") '[]'
  [W.U]::KeyWith(@(Shown)[0], 0x09, 0x11); Start-Sleep -Milliseconds 400
  $r = [W.U]::TabRect($strips[0], 0); Mouse $strips[0] 0x208 ($r.L + 5) (($r.T + $r.B) / 2); Start-Sleep -Milliseconds 700
  Check 'its console is the only tab' "$(Tabs 0) $(@(Shown).Count)" '1 1'
  Shot 'only-console'
  Button 0
  Check 'a folder opens there too' "$([W.U]::IsWindowVisible($l1)) $(@(Shown).Count)" 'True 0'
  [W.U]::KeyWith($l1, 0x09, 0x11); Start-Sleep -Milliseconds 500
  [W.U]::KeyWith(@(Shown)[0], 0x57, 0x11)
  Start-Sleep -Milliseconds 800
  Check 'Ctrl+W is the program''s' @(Consoles).Count 1
  $r = [W.U]::TabRect($strips[0], 0)   # the tab with files goes again
  for ($i = 0; $i -lt (Tabs 0); $i++) { $r = [W.U]::TabRect($strips[0], $i) }
  Mouse $strips[0] 0x208 ($r.L + 5) (($r.T + $r.B) / 2); Start-Sleep -Milliseconds 700
  $con = @(Shown)[0]
  [W.U]::KeyWith2($con, 0x57, 0x11, 0x10); Check 'Ctrl+Shift+W asks' (Answer 6) 'True'
  Check 'the last tab: files come instead' "$(@(Consoles).Count) $(Tabs 0) $([W.U]::IsWindowVisible($l1))" '0 1 True'

  # A console whose program ended closes without a question.
  Cmd 1
  SendKeys @(Shown)[0] "exit`r"; Start-Sleep 2; Shot 'ended'
  CloseX 1 1; Check 'an ended one does not ask' (Answer 7) 'False'
  Check 'and closes' "$(@(Consoles).Count) $(Tabs 1)" '0 1'

  # Tabs with files have the x too, but not the only one of a panel.
  Shot 'one-tab'
  [W.U]::KeyWith($l2, 0x54, 0x11); Start-Sleep -Milliseconds 600
  Check 'Ctrl+T makes a second tab' (Tabs 1) 2
  Shot 'two-tabs'
  CloseX 1 0; Start-Sleep -Milliseconds 600
  Check 'the x closes the one it is on' "$(Tabs 1) $([W.U]::IsWindowVisible($l2))" '1 True'
  CloseX 1 0; Start-Sleep -Milliseconds 600
  Check 'the only tab stays' (Tabs 1) 1
  Check 'still running' $p.HasExited 'False'
} finally {
  if (-not $p.HasExited) { $p.Kill() }
  Start-Sleep -Milliseconds 300
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
