# Files on an SSH server, smoke test. Needs a test server and an ssh that knows it as
# "testhost" (see the parameters): -Ssh is a wrapper around ssh.exe with a configuration
# and a known hosts file of its own, -Server starts the server (its argument: the folder
# to serve), -Password what it takes. Checks: the question about the host and the password,
# the listing, F7, F5 both ways, rename, F8, and a wrong password cancelled. Uses
# target\m4\release; files only in %TEMP%\sc-smoke-srv. -Shots <folder> saves pictures.
param(
  [Parameter(Mandatory)][string]$Ssh,
  [Parameter(Mandatory)][string]$Server,
  [Parameter(Mandatory)][string]$Password,
  [string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-srv'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p\tree\sub", "$t\q", "$t\srv\folder", "$t\home\.ssh" | Out-Null
'up' | Set-Content "$t\p\tree\sub\up.txt"; 'a' | Set-Content "$t\p\a.txt"
'hello' | Set-Content "$t\srv\readme.txt"; 'x' | Set-Content "$t\srv\.hidden"; 'y' | Set-Content "$t\srv\folder\y.txt"
"Host testhost`n" | Set-Content "$t\home\.ssh\config"
# An 'editor' that adds a line and ends.
"@echo more>>%1" | Set-Content "$t\ed.cmd" -Encoding ascii
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=dark
UndocumentedDarkMode=1

[Tools]
Editor=$t\ed.cmd

[LeftTabs]
Count=1
Active=0
Tab0=$t\p
Tab0Cursor=tree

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
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendSb(IntPtr h, uint m, IntPtr w, System.Text.StringBuilder l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
// A key with Ctrl or Shift held, as far as that window's thread can tell: nothing is typed.
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool on);
[DllImport("user32.dll")] public static extern bool GetKeyboardState(byte[] s);
[DllImport("user32.dll")] public static extern bool SetKeyboardState(byte[] s);
public static void KeyWith(IntPtr h, int vk, int mod) {
  uint pid, tid = GetWindowThreadProcessId(h, out pid), me = GetCurrentThreadId();
  AttachThreadInput(me, tid, true);
  byte[] old = new byte[256], now = new byte[256];
  GetKeyboardState(old); GetKeyboardState(now); now[mod] = 0x80; SetKeyboardState(now);
  SendMessageW(h, 0x100, (IntPtr)vk, IntPtr.Zero);
  SetKeyboardState(old); AttachThreadInput(me, tid, false);
}
public struct RECT { public int L, T, R, B; }
public static void Shot(IntPtr h, string file) {
  RECT r; GetWindowRect(h, out r);
  using (Bitmap b = new Bitmap(r.R - r.L, r.B - r.T)) {
    using (Graphics g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
    b.Save(file, System.Drawing.Imaging.ImageFormat.Png);
  }
}
'@
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -ceq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Shot($h, $name) { if ($Shots) { [W.U]::Shot($h, (Join-Path $Shots "$name.png")) } }
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function WaitRows($l, $n) { for ($i = 0; $i -lt 60 -and (Rows $l) -ne $n; $i++) { Start-Sleep -Milliseconds 100 }; Rows $l }
function WaitFile($f, $there = $true) { for ($i = 0; $i -lt 60 -and (Test-Path $f) -ne $there; $i++) { Start-Sleep -Milliseconds 100 }; Test-Path $f }
function Key($h, $vk) { [void][W.U]::PostMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]0); Start-Sleep -Milliseconds 350 }
function Dialog($title, $secs = 8) {
  for ($i = 0; $i -lt $secs * 10; $i++) { $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', $title); if ($d -ne [IntPtr]::Zero) { Start-Sleep -Milliseconds 400; return $d }; Start-Sleep -Milliseconds 100 }
  [IntPtr]::Zero
}
function Push($d, $id) { [void][W.U]::PostMessageW($d, 0x111, [IntPtr]$id, [IntPtr]0); Start-Sleep -Milliseconds 600 }
function Field($d, $id, $text) { [void][W.U]::SendText([W.U]::GetDlgItem($d, $id), 0x0C, [IntPtr]0, $text) }
function Text($h) { $sb = New-Object Text.StringBuilder 2048; [void][W.U]::SendSb($h, 0x0D, [IntPtr]2048, $sb); $sb.ToString() }
# The ssh button of a panel ($side 0 or 1), then keys in its menu.
function Menu($side, [int[]]$keys) {
  $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($(if ($side) { $l2 } else { $l1 }), [ref]$r)
  $m = New-Object W.U+RECT; [void][W.U]::GetWindowRect($main, [ref]$m)
  $left = $r.L - $m.L - [int](8 * $s)
  $x = [int]($left + (2 + ($drives + 1) * 42 + 25) * $s); $y = [int](13 * $s)
  [void][W.U]::PostMessageW($main, 0x201, [IntPtr]1, [IntPtr](($y -shl 16) -bor $x)); Start-Sleep -Milliseconds 700
  foreach ($k in $keys) { [void][W.U]::PostMessageW($main, 0x100, [IntPtr]$k, [IntPtr]0); Start-Sleep -Milliseconds 200 }
}

$srv = Start-Process $Server -ArgumentList "`"$t\srv`"" -PassThru -WindowStyle Hidden
$old = $env:USERPROFILE; $env:USERPROFILE = "$t\home"; $env:RUSTCOMMANDER_SSH = $Ssh
$p = Start-Process $exe -PassThru
$env:USERPROFILE = $old; $env:RUSTCOMMANDER_SSH = $null
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $l2 = [W.U]::FindWindowExW($main, $l1, 'SysListView32', $N)
  $s = [W.U]::GetDpiForWindow($main) / 96
  $drives = @([IO.DriveInfo]::GetDrives()).Count

  # The right panel: testhost > Files. A cancelled password first.
  Menu 1 0x28, 0x27, 0x0D
  $d = Dialog 'SSH'; Check 'asks whether to trust the server' ($d -ne [IntPtr]::Zero) 'True'; Shot $d 'trust'
  Push $d 6
  $d = Dialog 'SSH'; Check 'asks for the password' ((Text ([W.U]::GetDlgItem($d, 101))) -match 'password') 'True'; Shot $d 'password'
  Push $d 2; Start-Sleep 2
  Check 'Cancel does not ask again' ((Dialog 'SSH' 2) -eq [IntPtr]::Zero) 'True'
  Check 'and shows nothing' (Rows $l2) 1

  Menu 1 0x28, 0x27, 0x0D
  $d = Dialog 'SSH'; Field $d 100 $Password; Push $d 1
  Check 'lists the folder of the server' (WaitRows $l2 4) 4   # .. folder .hidden readme.txt
  Start-Sleep -Milliseconds 500; Shot $main 'files'

  # F5: the tree of the left panel goes up.
  Key $l1 0x74; $d = Dialog 'Copy'; Shot $d 'copy'
  Check 'the copy goes to the server' ((Text ([W.U]::GetDlgItem($d, 401))) -match '^testhost:/.*/srv/$') 'True'
  Push $d 1
  Check 'a folder went up' (WaitFile "$t\srv\tree\sub\up.txt") 'True'
  Check 'the list shows it' (WaitRows $l2 5) 5

  # Into it and back; then down with F5.
  function Cursor($l, $row) { for ($i = 0; $i -lt 12; $i++) { Key $l 0x26 | Out-Null }; for ($i = 0; $i -lt $row; $i++) { Key $l 0x28 | Out-Null } }
  Cursor $l2 1; Key $l2 0x0D
  Check 'Enter opens a folder' (WaitRows $l2 2) 2
  Cursor $l2 1; Key $l2 0x74; $d = Dialog 'Copy'; Push $d 1
  Check 'a file came down' (WaitFile "$t\p\y.txt") 'True'
  Check 'whole' "$(Get-Content "$t\p\y.txt")" 'y'
  Key $l2 0x08; Check 'Backspace goes up' (WaitRows $l2 5) 5

  # F7, F8.
  Key $l2 0x76; $d = Dialog 'New folder'; Field $d 100 'made here'; Push $d 1
  Check 'F7 makes a folder' (WaitFile "$t\srv\made here") 'True'
  Check 'and shows it' (WaitRows $l2 6) 6
  Cursor $l2 3; Key $l2 0x77; $d = Dialog 'Delete'; Push $d 1
  Check 'F8 deletes a tree' (WaitFile "$t\srv\tree" $false) 'False'
  Check 'and the list follows' (WaitRows $l2 5) 5
  Check 'nothing else went' (Test-Path "$t\srv\folder\y.txt") 'True'

  # F3 on a file (readme.txt is the last).
  Cursor $l2 4; Key $l2 0x72; $v = [IntPtr]::Zero
  for ($i = 0; $i -lt 40 -and $v -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $v = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, 'RustCommander.Viewer', $N) }
  Check 'F3 views a file' ((Text $v) -match 'readme\.txt') 'True'
  [void][W.U]::PostMessageW($v, 0x10, [IntPtr]0, [IntPtr]0); Start-Sleep -Milliseconds 400

  # F4: the changed copy goes back.
  Cursor $l2 4; Key $l2 0x73; $d = Dialog 'Rust Commander'; Shot $d 'save-back'
  Push $d 6; Start-Sleep 2
  Check 'F4 puts the edited file back' ("$(Get-Content "$t\srv\readme.txt")" -replace '\s+', ' ').Trim() 'hello more'
  # Shift+F6 (the menu has no item for it): the box, its text, Enter.
  Cursor $l2 2
  [W.U]::KeyWith($l2, 0x75, 0x10); Start-Sleep -Milliseconds 500
  $e = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'Edit', $N)
  [void][W.U]::SendText($e, 0x0C, [IntPtr]0, 'renamed'); [void][W.U]::PostMessageW($e, 0x100, [IntPtr]0x0D, [IntPtr]0)
  Check 'Shift+F6 renames' (WaitFile "$t\srv\renamed") 'True'
  # cd and F11.
  Key $l2 0x7A; Start-Sleep 2
  $con = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'RustCommander.Terminal', $N)
  Check 'F11 opens a console' ($con -ne [IntPtr]::Zero) 'True'
  Shot $main 'server-console'

  # The server goes: the panel says so, and the program lives on.
  $srv.Kill(); Start-Sleep 1
  [void][W.U]::PostMessageW($main, 0x111, [IntPtr]1027, [IntPtr]0)   # Refresh
  Start-Sleep 5; Shot $main 'lost'
  Check 'still running' $p.HasExited 'False'
} finally {
  if (-not $srv.HasExited) { $srv.Kill() }
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
