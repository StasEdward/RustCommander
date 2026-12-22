# Multi-Rename smoke test: Ctrl+M on marked files, the new names while typing, names that cannot be
# given, in a zip and a 7z, Rename, Undo, a swap by Find, a hidden neighbour, a failure, marks kept, Esc. Ctrl is held
# in the key state of the thread of the app alone, not on the keyboard. Uses target\m4\release;
# files only in %TEMP%\sc-smoke-multirename. With -Shots <folder> it saves pictures of the window.
param([string]$Shots = '', [string]$Theme = 'dark')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-multirename'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
foreach ($n in 'a', 'b', 'c') { [IO.File]::WriteAllText("$t\p\$n.txt", $n) }
$tar = "$env:SystemRoot\System32\tar.exe"
foreach ($x in 'zip', '7z') {
  New-Item -ItemType Directory "$t\$x" | Out-Null
  & $tar -a -cf "$t\$x\s.$x" -C "$t\p" a.txt b.txt c.txt
}
New-Item -ItemType Directory "$t\rar" | Out-Null
Copy-Item "$root\crates\sc-core\tests\data\rar\stored.rar" "$t\rar\s.rar"
[IO.File]::WriteAllText("$t\p\hidden.txt", 'h'); (Get-Item "$t\p\hidden.txt").Attributes = 'Hidden'
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=$Theme

[Panels]
ShowHidden=0
ShowSystem=0

[Update]
CheckAtStartup=0

[LeftTabs]
Count=4
Active=0
Tab0=$t\p
Tab1=$t\zip
Tab2=$t\7z
Tab3=$t\rar

[RightTabs]
Count=1
Active=0
Tab0=$t\q
"@ | Set-Content $ini -Encoding utf8

Add-Type -ReferencedAssemblies System.Drawing -Namespace W -Name U -UsingNamespace System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendSb(IntPtr h, uint m, IntPtr w, System.Text.StringBuilder l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool on);
[DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] s);
[DllImport("user32.dll")] static extern bool GetKeyboardState(byte[] s);
[DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
[DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, uint pid);
[DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
[DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, IntPtr n, uint t, uint f);
[DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, IntPtr n, uint t);
[DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, byte[] b, IntPtr n, out IntPtr w);
[DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] b, IntPtr n, out IntPtr r);
public struct RECT { public int L, T, R, B; }
public struct GUITHREADINFO { public int cbSize; public int flags; public IntPtr hwndActive, hwndFocus, hwndCapture, hwndMenuOwner, hwndMoveSize, hwndCaret; public RECT rcCaret; }
[DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint tid, ref GUITHREADINFO g);
public static IntPtr Focus(IntPtr h) {
  uint pid; uint tid = GetWindowThreadProcessId(h, out pid);
  GUITHREADINFO g = new GUITHREADINFO(); g.cbSize = Marshal.SizeOf(g);
  GetGUIThreadInfo(tid, ref g); return g.hwndFocus;
}
public static void Chord(IntPtr h, int vk, int held) {
  uint pid; uint tid = GetWindowThreadProcessId(h, out pid), me = GetCurrentThreadId();
  if (!AttachThreadInput(me, tid, true)) throw new Exception("cannot attach");
  byte[] old = new byte[256], now = new byte[256];
  try {
    GetKeyboardState(old); GetKeyboardState(now); now[held] = 0x80; SetKeyboardState(now);
    PostMessageW(h, 0x100, (IntPtr)vk, (IntPtr)1); System.Threading.Thread.Sleep(250);
    SetKeyboardState(old);
  } finally { AttachThreadInput(me, tid, false); }
}
// The text of a cell: LVM_GETITEMTEXTW with an LVITEMW and its buffer in the other process.
public static string Cell(IntPtr list, int row, int col) {
  uint pid; GetWindowThreadProcessId(list, out pid);
  IntPtr n, p = OpenProcess(0x38, false, pid), a = VirtualAllocEx(p, IntPtr.Zero, (IntPtr)1200, 0x3000, 4);
  try {
    byte[] item = new byte[88];
    BitConverter.GetBytes(col).CopyTo(item, 8);
    BitConverter.GetBytes(a.ToInt64() + 100).CopyTo(item, 24);
    BitConverter.GetBytes(500).CopyTo(item, 32);
    WriteProcessMemory(p, a, item, (IntPtr)88, out n);
    int len = (int)SendMessageW(list, 0x1073, (IntPtr)row, a);
    byte[] text = new byte[1000]; ReadProcessMemory(p, (IntPtr)(a.ToInt64() + 100), text, (IntPtr)1000, out n);
    return System.Text.Encoding.Unicode.GetString(text, 0, len * 2);
  } finally { VirtualFreeEx(p, a, IntPtr.Zero, 0x8000); CloseHandle(p); }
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
function Item($id) { [W.U]::GetDlgItem($d, $id) }
function SetField($id, $text) { [void][W.U]::SendText((Item $id), 0x0C, [IntPtr]0, $text); Start-Sleep -Milliseconds 100 }
function Field($id) { $sb = New-Object Text.StringBuilder 2048; [void][W.U]::SendSb((Item $id), 0x0D, [IntPtr]2048, $sb); $sb.ToString() }
function Push($id) { [void][W.U]::PostMessageW($d, 0x111, [IntPtr]$id, (Item $id)); Start-Sleep -Milliseconds 500 }
# Enter to whatever has the focus, as the keyboard gives it.
function Enter { [void][W.U]::PostMessageW([W.U]::Focus($d), 0x100, [IntPtr]0x0D, [IntPtr]1); Start-Sleep -Milliseconds 300 }
function Enabled($id) { [W.U]::IsWindowEnabled((Item $id)) }
function Column($col) {
  $l = Item $List; $rows = [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0)
  @(for ($i = 0; $i -lt $rows; $i++) { [W.U]::Cell($l, $i, $col) }) -join '|'
}
function Files { (Get-ChildItem "$t\p" -Force | Sort-Object Name | ForEach-Object { "$($_.Name)=$([IO.File]::ReadAllText($_.FullName))" }) -join ' ' }
function Shot($name) { if ($Shots) { [W.U]::Shot($d, (Join-Path $Shots "$name.png")) } }
function Panel-Key($vk) { [void][W.U]::PostMessageW($l1, 0x100, [IntPtr]$vk, [IntPtr]1); Start-Sleep -Milliseconds 200 }
function Find-Dialog {
  $x = [IntPtr]::Zero
  while (($x = [W.U]::FindWindowExW([IntPtr]::Zero, $x, '#32770', 'Multi-Rename')) -ne [IntPtr]::Zero) {
    [uint32]$owner = 0; [void][W.U]::GetWindowThreadProcessId($x, [ref]$owner)
    if ($owner -eq $p.Id) { return $x }
  }
  [IntPtr]::Zero
}
# Ctrl+M in the left panel.
function Open-It {
  [W.U]::Chord($l1, 0x4D, 0x11)
  for ($i = 0; $i -lt 30; $i++) {
    $script:d = Find-Dialog
    if ($script:d -ne [IntPtr]::Zero) { Start-Sleep -Milliseconds 300; return }
    Start-Sleep -Milliseconds 100
  }
  throw 'Ctrl+M opened nothing'
}
$Name, $Ext, $Find, $Replace, $Case, $Start, $Step, $Digits, $List, $Summary, $Undo, $Ok, $Close = 700, 701, 702, 703, 704, 705, 706, 707, 708, 709, 710, 1, 2
$first = 'a.txt=a b.txt=b c.txt=c hidden.txt=h'

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  [W.U]::Chord($l1, 0x41, 0x11) # Ctrl+A

  Open-It
  Check 'the marked files are listed' (Column 0) 'a.txt|b.txt|c.txt'
  Check 'the masks change nothing yet' "$(Field $Summary), Rename $(Enabled $Ok), Undo $(Enabled $Undo)" 'Nothing to rename, Rename False, Undo False'
  SetField $Name 'img_[C]'; SetField $Digits '2'
  Check 'the new names while typing' (Column 1) 'img_01.txt|img_02.txt|img_03.txt'
  Check 'how many' "$(Field $Summary), $(Enabled $Ok)" '3 will be renamed, True'
  Shot 'preview'
  SetField $Name 'same'; Start-Sleep -Milliseconds 400
  Check 'one name three times' "$(Field $Summary), $(Enabled $Ok), $(Column 2)" 'Nothing to rename, 3 problems, False, same new name twice|same new name twice|same new name twice'
  Shot 'problems'
  SetField $Name '[N'
  Check 'a mask that is not finished' "$(Enabled $Ok), $((Field $Summary).Length -gt 0)" 'False, True'
  SetField $Name '[N]'; SetField $Find 'b'; SetField $Replace 'hidden'
  Check 'the name of a hidden file' "$(Column 2), $(Enabled $Ok)" 'unchanged|the name is taken|unchanged, False'
  SetField $Find ''; SetField $Replace ''; SetField $Start 'x'
  Check 'a start that is not a number' (Field $Summary) 'Start: "x" is not a number'
  SetField $Start '1'; SetField $Name 'img_[C]'

  Push $Ok
  Check 'renamed on disk' (Files) 'hidden.txt=h img_01.txt=a img_02.txt=b img_03.txt=c'
  Check 'what became of them' "$(Field $Summary), $(Column 2)" '3 renamed, renamed|renamed|renamed'
  Check 'Undo is offered, the fields are off' "$(Enabled $Undo) $(Enabled $Name)" 'True False'
  Shot 'renamed'
  Push $Undo
  Check 'Undo brings the names back' (Files) $first
  Check 'and the fields' "$(Field $Summary), $(Enabled $Name), $(Field $Name)" '3 renamed back, True, img_[C]'

  # Only the case.
  SetField $Name '[N]'; SetField $Find 'c'; SetField $Replace 'C'
  Check 'only the case of a name' "$(Column 1), $(Field $Summary)" 'a.txt|b.txt|C.txt, 1 will be renamed'
  Push $Ok
  Check 'is changed on disk' ((Files) -clike '*C.txt=c*') 'True'
  Push $Undo; SetField $Find ''; SetField $Replace ''

  # A file that another program holds.
  $held = [IO.File]::Open("$t\p\b.txt", 'Open', 'Read', 'None')
  SetField $Name 'x[C]'; SetField $Digits '1'
  Push $Ok; $held.Close()
  Check 'a file in use fails alone' (Files) 'b.txt=b hidden.txt=h x1.txt=a x3.txt=c'
  Check 'the failure is first' "$(Field $Summary), $([W.U]::Cell((Item $List), 0, 0))" '2 renamed, 1 failed, b.txt'
  $wide = 1, 2 | ForEach-Object { [int][W.U]::SendMessageW((Item $List), 0x101D, [IntPtr]$_, [IntPtr]0) }
  Check 'the reason has the most room' ($wide[1] -gt 2 * $wide[0]) 'True'
  Shot 'failure'
  Push $Undo; Check 'Undo of the other two' (Files) $first

  # Nothing renamed at all: once the file is free, Rename again does it.
  $held = [IO.File]::Open("$t\p\b.txt", 'Open', 'Read', 'None')
  SetField $Name '[N]'; SetField $Find 'b'; SetField $Replace 'z'
  Push $Ok; $held.Close()
  Check 'all failed: the fields stay on' "$(Field $Summary), $(Enabled $Name), $(Field $Find), $(Enabled $Ok), $([W.U]::Cell((Item $List), 0, 0))" '0 renamed, 1 failed, True, b, True, b.txt'
  Push $Ok; Check 'and Rename tries again' (Files) 'a.txt=a c.txt=c hidden.txt=h z.txt=b'
  Push $Undo; SetField $Find ''; SetField $Replace ''; SetField $Name 'x[C]'

  Push $Ok; Push $Close
  Check 'closed' ([W.U]::IsWindow($d)) 'False'
  Start-Sleep -Milliseconds 700
  Open-It
  Check 'the marks went to the new names' (Column 0) 'x1.txt|x2.txt|x3.txt'

  # The counter runs back: x1 and x3 change places. Enter twice does not close the results.
  SetField $Start '3'; SetField $Step '-1'; SetField $Name 'x[C]'
  Check 'a swap' "$(Column 1), $(Column 2)" 'x3.txt|x2.txt|x1.txt, |unchanged|'
  [void][W.U]::PostMessageW((Item $Name), 0x100, [IntPtr]0x0D, [IntPtr]1); Start-Sleep -Milliseconds 500
  Check 'the list has the focus, not Close' ([W.U]::Focus($d) -eq (Item $List)) 'True'
  Enter
  Check 'Enter twice leaves the results' "$([W.U]::IsWindow($d)) $(Files)" 'True hidden.txt=h x1.txt=c x2.txt=b x3.txt=a'
  Push $Undo; Check 'the swap taken back' (Files) 'hidden.txt=h x1.txt=a x2.txt=b x3.txt=c'
  SetField $Name 'y[C]'
  [void][W.U]::PostMessageW((Item $Name), 0x100, [IntPtr]0x1B, [IntPtr]1); Start-Sleep -Milliseconds 400
  Check 'Esc closes and renames nothing' "$([W.U]::IsWindow($d)) $(Files)" 'False hidden.txt=h x1.txt=a x2.txt=b x3.txt=c'

  # In archives: one job, no Undo; the RAR cannot be changed.
  foreach ($x in 'zip', '7z') {
    [W.U]::Chord($l1, 0x09, 0x11); Start-Sleep -Milliseconds 700 # Ctrl+Tab
    Panel-Key 0x28; Panel-Key 0x0D; Start-Sleep -Milliseconds 700
    [W.U]::Chord($l1, 0x41, 0x11)
    Open-It
    Check "$x`: the files of the archive" (Column 0) 'a.txt|b.txt|c.txt'
    Check "$x`: no Undo" ([W.U]::IsWindowVisible((Item $Undo))) 'False'
    SetField $Name '[C]'; Push $Ok
    Check "$x`: Rename closes the window" ([W.U]::IsWindow($d)) 'False'
    for ($i = 0; $i -lt 50; $i++) { $names = (& $tar -tf "$t\$x\s.$x") -join ' '; if ($names -like '*1.txt*') { break }; Start-Sleep -Milliseconds 100 }
    Check "$x`: renamed in the archive" ($names.Split(' ') | Sort-Object) '1.txt 2.txt 3.txt'
    Check "$x`: with their contents" ((1..3 | ForEach-Object { & $tar -xOf "$t\$x\s.$x" "$_.txt" }) -join '') 'abc'
    Start-Sleep -Milliseconds 700
    Open-It
    Check "$x`: the marks are on the new names" (Column 0) '1.txt|2.txt|3.txt'
    Push $Close
  }
  [W.U]::Chord($l1, 0x09, 0x11); Start-Sleep -Milliseconds 700
  Panel-Key 0x28; Panel-Key 0x0D; Start-Sleep -Milliseconds 700
  Panel-Key 0x28; [W.U]::Chord($l1, 0x4D, 0x11); Start-Sleep -Milliseconds 500
  Check 'a RAR is refused' (Find-Dialog) '0'
  [W.U]::Chord($l1, 0x09, 0x11); Start-Sleep -Milliseconds 700 # the first tab again

  # Smaller and larger.
  Open-It
  [void][W.U]::SetWindowPos($d, [IntPtr]::Zero, 0, 0, 100, 100, 6); Start-Sleep -Milliseconds 200; Shot 'small'
  $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($d, [ref]$r)
  Check 'not smaller than its controls' (($r.R - $r.L) -gt 400) 'True'
  [void][W.U]::SetWindowPos($d, [IntPtr]::Zero, 0, 0, 1500, 900, 6); Start-Sleep -Milliseconds 200; Shot 'large'
  Push $Close
  [void][W.U]::PostMessageW($main, 0x10, [IntPtr]0, [IntPtr]0)
  [void]$p.WaitForExit(10000); Check 'the app exits' $p.HasExited 'True'
}
finally {
  if ($held) { $held.Close() }
  if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad -eq 0) { 'smoke_multirename: all passed' } else { "smoke_multirename: $($script:bad) FAILED" }
