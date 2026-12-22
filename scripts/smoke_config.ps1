# Configuration window smoke test: the sections and their pages, the keys in the list, a
# change on every page, Apply (by keyboard too), OK, Cancel, the section it opens on, a change
# of theme while it is open, and what reaches the panels and the INI. Uses target\m4\release;
# files only in %TEMP%\sc-smoke-config. With -Shots <folder> it saves pictures of the window.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-config'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'h' | Set-Content "$t\p\h.txt"
(Get-Item "$t\p\h.txt").Attributes = 'Hidden'
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=dark
UndocumentedDarkMode=1

[Panels]
ShowHidden=0
ShowSystem=0

[Tools]
Editor=code.exe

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

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $bar = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'RustCommander.ButtonBar', $N)
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $rows = Rows $l1
  Check 'the bar is there' ([W.U]::IsWindowVisible($bar)) 'True'

  Cmd $main 1028; $d = Dialog 'Configuration'; $list = Item $d 700
  Check 'eight sections' ([int][W.U]::SendMessageW($list, 0x018B, [IntPtr]0, [IntPtr]0)) 8
  Check 'it opens on Layout' (Section $d) 'Layout'
  Check 'Apply waits for a change' (CanApply $d) 'False'
  Check 'the focus is on the list' ([W.U]::Focus($d) -eq $list) 'True'
  Shot $d 'layout'

  # Down and Up through the list, over the heading.
  Key $list 0x28; Check 'Down: Display' (Section $d) 'Display'; Shot $d 'display'
  Key $list 0x28; Check 'Down: Font' (Section $d) 'Font'; Shot $d 'font'
  Key $list 0x28; Check 'Down: Color' (Section $d) 'Color'; Shot $d 'color'
  Key $list 0x28; Check 'Down: the heading keeps the highlight' (Row $d) 4
  Check 'the heading shows Edit/View' (Section $d) 'Edit/View'
  Check 'that page has the editor field' ((Item (Page $d) 740) -ne [IntPtr]::Zero) 'True'
  Shot $d 'operation'
  Key $list 0x28; Check 'Down: on to Edit/View' "$(Row $d) $(Section $d)" '5 Edit/View'
  Key $list 0x28; Check 'Down: Hotkeys' (Section $d) 'Hotkeys'; Shot $d 'hotkeys'
  Key $list 0x28; Check 'Down: Updates' (Section $d) 'Updates'; Shot $d 'updates'
  Key $list 0x26; Key $list 0x26; Key $list 0x26; Check 'Up three times: the heading again, no bounce' "$(Row $d) $(Section $d)" '4 Edit/View'
  Key $list 0x26; Check 'Up: Color' (Section $d) 'Color'
  Key $list 0x24; Check 'Home: Layout' (Section $d) 'Layout'

  # Layout: the text of the box unchecks it; Apply by keyboard.
  $pg = Page $d
  Check 'the box shows the setting' (Checked $pg 710) 'True'
  Label $pg 711
  Check 'a click on the text turns the box over' (Checked $pg 710) 'False'
  Check 'Apply is there for it' (CanApply $d) 'True'
  $box = Item $pg 710
  Key $list 0x09; Check 'Tab: from the list into the page' ([W.U]::Focus($d) -eq $box) 'True'
  Key $box 0x20; Check 'Space on the box turns it over' (Checked $pg 710) 'True'
  Check 'as applied again: nothing for Apply' (CanApply $d) 'False'
  Key $box 0x20; Check 'Space again: unchecked, and Apply is there' "$(Checked $pg 710) $(CanApply $d)" 'False True'
  $apply = Item $d 703
  for ($i = 0; $i -lt 6 -and [W.U]::Focus($d) -ne $apply; $i++) { Key ([W.U]::Focus($d)) 0x09 }
  Check 'Tab reaches Apply' ([W.U]::Focus($d) -eq $apply) 'True'
  Key $apply 0x20; Start-Sleep -Milliseconds 600
  Check 'Apply leaves the window open' ([W.U]::IsWindow($d)) 'True'
  Check 'Apply has nothing left' (CanApply $d) 'False'
  Check 'the focus left the disabled button for the list' ([W.U]::Focus($d) -eq $list) 'True'
  Check 'the bar is hidden' ([W.U]::IsWindowVisible($bar)) 'False'

  # Display: hidden files.
  Key $list 0x28; $pg = Page $d
  Label $pg 725; Push $d 703; Start-Sleep -Milliseconds 800
  Check 'the hidden file is listed' (Rows $l1) ($rows + 1)

  # Color: to the light theme while the window is open.
  Key $list 0x28; Key $list 0x28; $pg = Page $d; $combo = Item $pg 730
  [void][W.U]::SendMessageW($combo, 0x014E, [IntPtr]1, [IntPtr]0)
  [void][W.U]::SendMessageW($pg, 0x111, [IntPtr](0x10000 -bor 730), $combo)
  Check 'another theme: Apply is there' (CanApply $d) 'True'
  Push $d 703; Start-Sleep -Milliseconds 800
  Check 'the window answers after the change of theme' (Section $d) 'Color'
  Check 'and Apply has nothing left' (CanApply $d) 'False'
  Shot $d 'color-light'; Shot $main 'main-light'

  # Edit/View: an emptied field is the default editor.
  Key $list 0x28; Key $list 0x28; $pg = Page $d
  Check 'the editor of the settings' (Field $pg 740) 'code.exe'
  SetField $pg 740 '   '
  Check 'an emptied editor is a change' (CanApply $d) 'True'
  Push $d 703
  Check 'the field shows the default editor' (Field $pg 740) 'notepad.exe'
  Check 'and Apply has nothing left' (CanApply $d) 'False'
  Shot $d 'editview-light'
  # Enter typed in a field of a page is the frame's OK.
  SetField $pg 740 'write.exe'; Key (Item $pg 740) 0x0D; Start-Sleep -Milliseconds 400
  Check 'Enter in a field of a page closes the window as OK' ([W.U]::IsWindow($d)) 'False'

  # It opens where it was closed. Cancel takes nothing over.
  Cmd $main 1028; $d = Dialog 'Configuration'; $list = Item $d 700
  Check 'it opens on the section it was closed on' "$(Row $d) $(Section $d)" '5 Edit/View'
  Check 'Enter kept the editor' (Field (Page $d) 740) 'write.exe'
  Key $list 0x28; Key $list 0x28; $pg = Page $d
  Check 'updates are off' (Checked $pg 750) 'False'
  Label $pg 755; Check 'checked' (Checked $pg 750) 'True'
  # Esc typed in a control of a page is the frame's Cancel.
  Key (Item $pg 750) 0x1B; Start-Sleep -Milliseconds 400
  Check 'Esc in a page closes the window' ([W.U]::IsWindow($d)) 'False'
  Cmd $main 1028; $d = Dialog 'Configuration'
  Check 'Esc left the box as it was' (Checked (Page $d) 750) 'False'
  Push $d 2
  Check 'the Cancel button closes the window' ([W.U]::IsWindow($d)) 'False'

  # The program ends as its user ends it; then the INI has what was applied.
  Check 'still running' $p.HasExited 'False'
  [void]$p.CloseMainWindow(); [void]$p.WaitForExit(5000)
  Check 'it ended' $p.HasExited 'True'
  Check 'the theme is saved' (Ini 'Theme' 'Mode').ToLower() 'light'
  Check 'hidden files are saved' (Ini 'Panels' 'ShowHidden') '1'
  Check 'the editor is saved' (Ini 'Tools' 'Editor') 'write.exe'
  Check 'the hidden bar is saved' (Ini 'ButtonBar' 'Show') '0'
  Check 'the update check is as it was' (Ini 'Update' 'CheckAtStartup') '0'
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
