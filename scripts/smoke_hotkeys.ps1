# Hotkeys smoke test: keys from the INI in the panel and in the command line, the menu texts, and
# the Hotkeys page: find, assign, remove, default keys, Apply, Cancel, and what is saved. Ctrl and
# Shift are held in the key state of the thread of the app alone, not on the keyboard. Uses target\m4\release; files only
# in %TEMP%\sc-smoke-hotkeys. With -Shots <folder> it saves pictures of the page.
param([string]$Shots = '', [string]$Theme = 'dark')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-hotkeys'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'h' | Set-Content "$t\p\h.txt"
(Get-Item "$t\p\h.txt").Attributes = 'Hidden'
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=$Theme
UndocumentedDarkMode=1

[Panels]
ShowHidden=0
ShowSystem=0

[Tools]
Editor=code.exe

[Hotkeys]
cm_MkDir=F9
cm_Copy=nonsense

[Update]
CheckAtStartup=0

[LeftTabs]
Count=1
Active=0
Tab0=$t\p

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[ButtonBar]
Show=1
Count=1
Cmd0=notepad.exe
"@ | Set-Content $ini -Encoding utf8

Add-Type -ReferencedAssemblies System.Drawing -Namespace W -Name U -UsingNamespace System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetMenuStringW(IntPtr m, uint id, System.Text.StringBuilder s, int n, uint f);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendSb(IntPtr h, uint m, IntPtr w, System.Text.StringBuilder l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint tid, ref GUITHREADINFO g);
public struct RECT { public int L, T, R, B; }
public struct GUITHREADINFO { public int cbSize; public int flags; public IntPtr hwndActive, hwndFocus, hwndCapture, hwndMenuOwner, hwndMoveSize, hwndCaret; public RECT rcCaret; }
public static IntPtr Focus(IntPtr h) {
  uint pid; uint tid = GetWindowThreadProcessId(h, out pid);
  GUITHREADINFO g = new GUITHREADINFO(); g.cbSize = Marshal.SizeOf(g);
  GetGUIThreadInfo(tid, ref g); return g.hwndFocus;
}
[DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool on);
[DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] s);
[DllImport("user32.dll")] static extern bool GetKeyboardState(byte[] s);
[DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
public static void Chord(IntPtr h, uint m, int vk, int lparam, int[] held) {
  uint pid; uint tid = GetWindowThreadProcessId(h, out pid), me = GetCurrentThreadId();
  if (!AttachThreadInput(me, tid, true)) throw new Exception("cannot attach");
  byte[] old = new byte[256], now = new byte[256];
  try {
    GetKeyboardState(old); GetKeyboardState(now);
    foreach (int k in held) now[k] = 0x80;
    SetKeyboardState(now);
    PostMessageW(h, m, (IntPtr)vk, (IntPtr)lparam); System.Threading.Thread.Sleep(250);
    SetKeyboardState(old);
  } finally { AttachThreadInput(me, tid, false); }
}
public static bool InMenu(IntPtr h) {
  uint pid; uint tid = GetWindowThreadProcessId(h, out pid);
  GUITHREADINFO g = new GUITHREADINFO(); g.cbSize = Marshal.SizeOf(g);
  GetGUIThreadInfo(tid, ref g); return (g.flags & 4) != 0;
}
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
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function Cmd($main, $id) { [void][W.U]::PostMessageW($main, 0x111, [IntPtr]$id, [IntPtr]0); Start-Sleep -Milliseconds 500 }
function Ini($section, $key) {
  $in = $false
  foreach ($line in Get-Content $ini -Encoding utf8) {
    if ($line -match '^\[(.*)\]') { $in = $matches[1] -eq $section }
    elseif ($in -and $line -match "^$key=(.*)$") { return $matches[1] }
  }
  ''
}
function Dialog($title) {
  for ($i = 0; $i -lt 30; $i++) {
    $d = [IntPtr]::Zero
    while (($d = [W.U]::FindWindowExW([IntPtr]::Zero, $d, '#32770', $title)) -ne [IntPtr]::Zero) {
      [uint32]$owner = 0; [void][W.U]::GetWindowThreadProcessId($d, [ref]$owner)
      if ($owner -eq $p.Id) { Start-Sleep -Milliseconds 500; return $d }
    }
    Start-Sleep -Milliseconds 100
  }
  throw "no dialog '$title'"
}
function Shot($h, $name) { if ($Shots) { [W.U]::Shot($h, (Join-Path $Shots "$name.png")) } }
function Item($d, $id) { [W.U]::GetDlgItem($d, $id) }
function SetField($d, $id, $text) { [void][W.U]::SendText((Item $d $id), 0x0C, [IntPtr]0, $text); Start-Sleep -Milliseconds 150 }
function Field($d, $id) { $sb = New-Object Text.StringBuilder 2048; [void][W.U]::SendSb((Item $d $id), 0x0D, [IntPtr]2048, $sb); $sb.ToString() }
function Push($d, $id) { [void][W.U]::PostMessageW($d, 0x111, [IntPtr]$id, (Item $d $id)); Start-Sleep -Milliseconds 500 }
# A key to a window, as typed: it goes through the dialog's own handling of keys.
function Key($h, $vk) {
  [void][W.U]::PostMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]1)
  [void][W.U]::PostMessageW($h, 0x101, [IntPtr]$vk, [IntPtr]0xC0000001)
  Start-Sleep -Milliseconds 200
}
# The page shown: the visible one of the frame's child dialogs.
function Page($d) {
  $c = [IntPtr]::Zero
  while (($c = [W.U]::FindWindowExW($d, $c, '#32770', $N)) -ne [IntPtr]::Zero) { if ([W.U]::IsWindowVisible($c)) { return $c } }
  throw 'no page is shown'
}
function Section($d) { Field $d 701 }
function Row($d) { [int][W.U]::SendMessageW((Item $d 700), 0x0188, [IntPtr]0, [IntPtr]0) }
function CanApply($d) { [W.U]::IsWindowEnabled((Item $d 703)) }
function Checked($page, $id) { [int][W.U]::SendMessageW((Item $page $id), 0x00F0, [IntPtr]0, [IntPtr]0) -eq 1 }
# A click on the text beside a check box.
function Label($page, $id) { [void][W.U]::SendMessageW($page, 0x111, [IntPtr]$id, (Item $page $id)); Start-Sleep -Milliseconds 150 }

# F10 and keys with Alt come as WM_SYSKEYDOWN; bit 29 of lParam is Alt.
function SysKey($h, $vk, $alt) {
  $l = if ($alt) { 0x20000001 } else { 1 }
  [void][W.U]::PostMessageW($h, 0x104, [IntPtr]$vk, [IntPtr]$l); Start-Sleep -Milliseconds 200
}
# Is a dialog with this title there after a moment? It is closed again.
function Opens($title) {
  Start-Sleep -Milliseconds 500
  $x = [IntPtr]::Zero
  while (($x = [W.U]::FindWindowExW([IntPtr]::Zero, $x, '#32770', $title)) -ne [IntPtr]::Zero) {
    [uint32]$owner = 0; [void][W.U]::GetWindowThreadProcessId($x, [ref]$owner)
    if ($owner -eq $p.Id) { Push $x 2; return $true }
  }
  $false
}
function MenuText($id) { $sb = New-Object Text.StringBuilder 200; [void][W.U]::GetMenuStringW([W.U]::GetMenu($main), $id, $sb, 200, 0); $sb.ToString() -replace "`t", ' > ' }
function Count($pg) { [int][W.U]::SendMessageW((Item $pg 781), 0x018B, [IntPtr]0, [IntPtr]0) }
function Chosen($pg) {
  $l = Item $pg 781; $row = [W.U]::SendMessageW($l, 0x0188, [IntPtr]0, [IntPtr]0)
  $sb = New-Object Text.StringBuilder 300; [void][W.U]::SendSb($l, 0x0189, $row, $sb); $sb.ToString() -replace "`t", ' > '
}
function Enabled($pg, $id) { [W.U]::IsWindowEnabled((Item $pg $id)) }
function OpenPage {
  Cmd $main 1028; $script:d = Dialog 'Configuration'; $list = Item $d 700
  for ($i = 0; $i -lt 8 -and (Section $d) -ne 'Hotkeys'; $i++) { Key $list 0x28 }
  $script:pg = Page $d
}
$Shift, $Ctrl = 0x10, 0x11
function Held($h, $vk, $mods) { [W.U]::Chord($h, 0x100, $vk, 1, $mods) }
function Width($l) { [int][W.U]::SendMessageW($l, 0x101D, [IntPtr]0, [IntPtr]0) }
$F4, $F5, $F7, $F9, $F10 = 0x73, 0x74, 0x76, 0x78, 0x79
$pack = 1043

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $combo = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'ComboBox', $N)
  $edit = [W.U]::FindWindowExW($combo, [IntPtr]::Zero, 'Edit', $N)
  Key $l1 0x28 # the cursor on a file

  # The keys of the INI.
  Key $l1 $F9; Check 'F9 makes a folder' (Opens 'New folder') 'True'
  Key $l1 $F7; Check 'F7 was taken off' (Opens 'New folder') 'False'
  Key $l1 $F5; Check 'a line that cannot be read: F5 still copies' (Opens 'Copy') 'True'
  SysKey $l1 $F5 $true; Check 'Alt+F5 packs' (Opens 'Pack files') 'True'
  Key $edit $F9; Check 'F9 in the command line makes a folder too' (Opens 'New folder') 'True'
  Check 'the menu shows the key' (MenuText $pack) 'Pac&k... > Alt+F5'

  # The page: find a command, give it the key of another.
  OpenPage
  Check 'the page is there' (Section $d) 'Hotkeys'
  Check 'it lists the commands' ((Count $pg) -gt 60) 'True'
  Check 'the first key is in the field' (Field $pg 782) 'F3'
  Shot $d "hotkeys-$Theme"
  SetField $pg 780 'pack'
  Check 'Find leaves one' "$(Count $pg) $(Chosen $pg)" '1 Pack > Alt+F5'
  Check 'with its key in the field' (Field $pg 782) 'Alt+F5'
  Check 'Remove is there, Assign is not' "$(Enabled $pg 784) $(Enabled $pg 783)" 'True False'
  $key = Item $pg 782
  Key $key $F5
  Check 'the field shows the key' (Field $pg 782) 'F5'
  Check 'the line names who has it' (Field $pg 786) 'Used by: Copy'
  Shot $d "conflict-$Theme"
  Check 'nothing to apply yet' (CanApply $d) 'False'
  Key $key 0x41; Check 'a letter cannot be assigned' "$(Field $pg 786) $(Enabled $pg 783)" 'Types into the command line False'
  Key $key 0x08; Check 'Backspace empties the field' (Field $pg 782) ''
  Key $key $F5; Push $pg 783
  Check 'Pack has both' (Chosen $pg) 'Pack > Alt+F5, F5'
  Check 'Apply is there' (CanApply $d) 'True'
  Push $d 703; Check 'applied' (CanApply $d) 'False'
  Check 'the menu still shows the first key' (MenuText $pack) 'Pac&k... > Alt+F5'

  # A key taken off does nothing, also in the command line, where F4 would open the history.
  SetField $pg 780 'F4'
  Check 'Find looks at the keys' (Chosen $pg) 'Edit > F4'
  Push $pg 784; Check 'Remove' "$(Count $pg) $(Field $pg 782)" '2 Shift+F4'
  SetField $pg 780 'pack'; Key $key $F10; SysKey $key $F10 $false
  Check 'F10 can be had' "$(Field $pg 782) $(Field $pg 786)" 'F10 Free'
  Push $pg 783; Push $d 1
  Check 'OK closes' ([W.U]::IsWindow($d)) 'False'
  Key $edit $F4; Check 'F4 in the command line: no history' ([int][W.U]::SendMessageW($combo, 0x157, [IntPtr]0, [IntPtr]0)) 0
  Key $l1 $F5; Check 'F5 packs now' (Opens 'Pack files') 'True'
  SysKey $l1 $F10 $false; Check 'F10 packs' (Opens 'Pack files') 'True'
  Check 'and opens no menu' ([W.U]::InMenu($main)) 'False'
  Start-Sleep -Milliseconds 500
  Check 'saved: Pack' (Ini 'Hotkeys' 'cm_PackFiles') 'Alt+F5 | F5 | F10'
  Check 'saved: Copy has none' ([bool](Select-String -Path $ini -Pattern '^cm_Copy=$')) 'True'

  # Cancel takes nothing over.
  OpenPage; SetField $pg 780 'pack'; Push $pg 784; Check 'Remove takes the key in the field' (Chosen $pg) 'Pack > F5, F10'
  Push $d 2
  Check 'Cancel leaves the menu' (MenuText $pack) 'Pac&k... > Alt+F5'
  Check 'and the INI' (Ini 'Hotkeys' 'cm_PackFiles') 'Alt+F5 | F5 | F10'

  # Ctrl and Shift: the field takes what would work the dialog without them.
  OpenPage; $key = Item $pg 782
  Held $key 0x43 ($Ctrl, $Shift); Check 'Ctrl+Shift+C' "$(Field $pg 782) $(Field $pg 786)" 'Ctrl+Shift+C Free'
  Held $key 0x09 @($Ctrl); Check 'Ctrl+Tab' "$(Field $pg 782) $(Field $pg 786)" 'Ctrl+Tab Used by: Next Tab'
  Held $key 0x0D @($Ctrl); Check 'Ctrl+Enter' "$(Field $pg 782) $([W.U]::IsWindow($d))" 'Ctrl+Enter True'
  SysKey $key 0x46 $true; Check 'Alt+F' "$(Field $pg 782) $(Field $pg 786)" 'Alt+F Opens the menus'
  SetField $pg 780 'target ='; Held $key 0x54 ($Ctrl, $Shift); Push $pg 783
  Check 'Ctrl+Shift+T is free to have' (Chosen $pg) 'Target = Source > Ctrl+Shift+T'
  SetField $pg 780 'select all'; Held $key 0x6B @($Ctrl); Push $pg 784
  Check 'Ctrl+Num + taken off' (Chosen $pg) 'Select All > Ctrl+A'
  Push $d 1
  $l2 = [W.U]::FindWindowExW($main, $l1, 'SysListView32', $N)
  $other = Rows $l2; Held $l1 0x54 ($Ctrl, $Shift); Start-Sleep -Milliseconds 600
  Check 'Ctrl+Shift+T: the other panel shows this folder' "$($other -ne (Rows $l1)) $((Rows $l2) -eq (Rows $l1))" 'True True'
  [void][W.U]::SendMessageW($l1, 0x101E, [IntPtr]0, [IntPtr]333)
  $w = Width $l1; Held $l1 0x6B @($Ctrl); Check 'Ctrl+Num + leaves the columns alone' (Width $l1) $w
  Held $l1 0x6B ($Ctrl, $Shift); Check 'and with Shift too' (Width $l1) $w

  # Help > Hotkeys: the table. Esc, Enter and the button close it.
  Cmd $main 1045; $h = Dialog 'Hotkeys'
  $table = [W.U]::FindWindowExW($h, [IntPtr]::Zero, 'SysListView32', $N)
  Check 'the table has the keys' ((Rows $table) -gt 60) 'True'
  Check 'the table has the focus' ([W.U]::Focus($h)) $table
  Shot $h "table-$Theme"
  Key $table 0x1B; Check 'Esc closes the table' ([W.U]::IsWindow($h)) 'False'
  Cmd $main 1045; $h = Dialog 'Hotkeys'; Push $h 2; Check 'and so does Close' ([W.U]::IsWindow($h)) 'False'

  # Back to the defaults.
  OpenPage; Push $pg 785; Push $d 1; Start-Sleep -Milliseconds 700
  Check 'no keys in the INI' ([bool](Select-String -Path $ini -Pattern '^\[Hotkeys\]')) 'False'
  Key $l1 $F7; Check 'F7 makes a folder again' (Opens 'New folder') 'True'
  Check 'still running' $p.HasExited 'False'
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
