# Fonts and colors smoke test: the default look, a font and colors from the INI, the Font and
# Color pages (Default buttons, Windows' color and font dialogs opened, centred, cancelled and
# answered), what Apply does to the panels, and an INI with lines that cannot be used. Uses
# target\m4\release; files only in %TEMP%\sc-smoke-look. With -Shots <folder> it saves pictures.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-look'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
1..60 | ForEach-Object { "$_" | Set-Content "$t\p\report $_.txt" }
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }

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
public static string Pixel(IntPtr top, IntPtr h, int x, int y) {
  RECT t, r; GetWindowRect(top, out t); GetWindowRect(h, out r);
  using (Bitmap b = new Bitmap(t.R - t.L, t.B - t.T)) {
    using (Graphics g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); PrintWindow(top, dc, 2); g.ReleaseHdc(dc); }
    Color c = b.GetPixel(r.L - t.L + x, r.T - t.T + y); return String.Format("{0:X2}{1:X2}{2:X2}", c.R, c.G, c.B);
  }
}
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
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
# The app with these sections in its INI.
function Start-App($look, $mode = 'dark') {
  "[Theme]`r`nMode=$mode`r`n[Update]`r`nCheckAtStartup=0`r`n[LeftTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\p`r`n[RightTabs]`r`nCount=1`r`nActive=0`r`nTab0=$t\q`r`n$look" | Set-Content $ini -Encoding utf8
  $script:p = Start-Process $exe -PassThru
  Start-Sleep 2; $p.Refresh(); $script:main = $p.MainWindowHandle
  $script:l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
}
function Stop-App { [void]$p.CloseMainWindow(); [void]$p.WaitForExit(5000); Check 'it ended' $p.HasExited 'True' }
function Back { '{0:X6}' -f [int][W.U]::SendMessageW($l1, 0x1000, [IntPtr]0, [IntPtr]0) }   # blue, green, red
function PerPage { [int][W.U]::SendMessageW($l1, 0x1028, [IntPtr]0, [IntPtr]0) }
# The configuration window on Font (Layout, Display, Font) or, one further, on Color.
function Open-Config($downs) {
  Cmd $main 1028; $script:d = Dialog 'Configuration'; $script:list = Item $d 700
  Key $list 0x24; 1..$downs | ForEach-Object { Key $list 0x28 }
}
# A dialog of Windows opened from ours: the app's other visible dialog.
function Inner {
  for ($i = 0; $i -lt 40; $i++) {
    $w = [IntPtr]::Zero
    while (($w = [W.U]::FindWindowExW([IntPtr]::Zero, $w, '#32770', $N)) -ne [IntPtr]::Zero) {
      [uint32]$owner = 0; [void][W.U]::GetWindowThreadProcessId($w, [ref]$owner)
      if ($owner -eq $p.Id -and $w -ne $d -and [W.U]::IsWindowVisible($w)) { Start-Sleep -Milliseconds 300; return $w }
    }
    Start-Sleep -Milliseconds 100
  }
  throw 'no dialog of Windows came up'
}
function Off($a, $b) {
  $x = New-Object W.U+RECT; $y = New-Object W.U+RECT
  [void][W.U]::GetWindowRect($a, [ref]$x); [void][W.U]::GetWindowRect($b, [ref]$y)
  [Math]::Max([Math]::Abs($x.L + $x.R - $y.L - $y.R), [Math]::Abs($x.T + $x.B - $y.T - $y.B)) / 2
}

# The Windows message font as the Font page names it when no list font is chosen.
Add-Type -AssemblyName System.Drawing
$ui = [System.Drawing.SystemFonts]::MessageBoxFont
$uiFont = "$($ui.Name), $([Math]::Round($ui.SizeInPoints)) pt"

try {
  '1. nothing set: the look as built in'
  Start-App ''
  # The bar hidden and shown lays the window out: at the start the columns are not fitted yet
  # to the vertical scroll bar, and a horizontal one takes a row.
  Cmd $main 1035; Cmd $main 1035; $rows = PerPage
  Check 'the built-in background' (Back) '191919'
  Open-Config 2; $pg = Page $d
  Check 'the Font page' (Section $d) 'Font'
  Check 'the list font is named' (Field $pg 760) "$uiFont - report.pdf"
  Check 'the monospace font is named' (Field $pg 763) 'Consolas, 10 pt - fn main() {}'
  Push $pg 762; Push $pg 765
  Check 'Default changes nothing here' (CanApply $d) 'False'
  Shot $d 'font'
  Push $pg 761; $w = Inner
  Check 'the font dialog is in the middle of the window' ((Off $w $d) -le 1) 'True'
  Shot $w 'font-dialog'
  Push $w 2; Check 'its Cancel changes nothing' (CanApply $d) 'False'
  Push $pg 761; $w = Inner; Push $w 1
  Check 'its OK on the default font is no change' "$(CanApply $d) $(Field $pg 760)" 'False Segoe UI, 9 pt - report.pdf'
  Push $pg 764; $w = Inner; Push $w 1
  Check 'nor on the monospace one' "$(CanApply $d) $(Field $pg 763)" 'False Consolas, 10 pt - fn main() {}'

  Key $list 0x28; $pg = Page $d; Shot $d 'color'
  Check 'the colors of the theme the app is in' ([int][W.U]::SendMessageW((Item $pg 732), 0x147, [IntPtr]0, [IntPtr]0)) 0
  Push $pg 770; $w = Inner
  Check 'the color dialog is in the middle of the window' ((Off $w $d) -le 1) 'True'
  Push $w 2; Check 'its Cancel changes nothing' (CanApply $d) 'False'
  Push $pg 770; $w = Inner
  SetField $w 706 '64'; SetField $w 707 '32'; SetField $w 708 '16'; Push $w 1
  Check 'a chosen color is a change' (CanApply $d) 'True'
  Push $d 703; Start-Sleep -Milliseconds 400
  Check 'Apply paints the list in it' (Back) '102040'
  Check 'and has nothing left' (CanApply $d) 'False'
  Push $d 1; Stop-App
  Check 'the color is saved' (Ini 'Colors.Dark' 'ListBg') '#402010'
  Check 'and nothing of the light theme' (Ini 'Colors.Light' 'ListBg') ''

  '2. a font and colors from the INI'
  Start-App "[Fonts]`r`nList=Segoe UI,20`r`nMono=Consolas,12,bold`r`n[Colors.Dark]`r`nListBg=#102030`r`nMarked=#12`r`n[Colors.Light]`r`nListBg=#FFFFEE`r`n"
  Check 'the background of the INI' (Back) '302010'
  Check 'fewer rows in the larger font' ((PerPage) -lt $rows) 'True'
  Shot $main 'main-20pt'
  # The rename box: two clicks on a name, a pause apart, as the user starts one. It is in the
  # list's font, as tall as a row of 20 points (40 pixels of header and of row at 96 DPI).
  $s = [W.U]::GetDpiForWindow($main) / 96; $y = [int]((40 + 41 + 20) * $s); $x = [int](60 * $s)
  $lp = [IntPtr](($y -shl 16) -bor $x); $dbl = 500
  foreach ($i in 1, 2) {
    [void][W.U]::PostMessageW($l1, 0x201, [IntPtr]1, $lp); [void][W.U]::PostMessageW($l1, 0x202, [IntPtr]0, $lp)
    Start-Sleep -Milliseconds 1600
  }
  $e = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'Edit', $N)
  Check 'a rename box came' ($e -ne [IntPtr]::Zero) 'True'
  if ($e -ne [IntPtr]::Zero) {
    $r = New-Object W.U+RECT; [void][W.U]::GetWindowRect($e, [ref]$r)
    Check 'it is as tall as the large rows' (($r.B - $r.T) -ge 32 * $s) 'True'
    Shot $main 'rename-20pt'
    [void][W.U]::PostMessageW($e, 0x100, [IntPtr]0x1B, [IntPtr]0); Start-Sleep -Milliseconds 400
  }
  Open-Config 2; $pg = Page $d; Shot $d 'font-set'
  Check 'the page names the font of the INI' (Field $pg 760) 'Segoe UI, 20 pt - report.pdf'
  Check 'and the bold one' (Field $pg 763) 'Consolas, 12 pt, bold - fn main() {}'
  Push $pg 762; Push $pg 765; Key $list 0x28; $pg = Page $d; Push $pg 733
  Check 'defaults are a change' (CanApply $d) 'True'
  Push $d 703; Start-Sleep -Milliseconds 400
  Check 'the built-in background again' (Back) '191919'
  Check 'and as many rows as before' (PerPage) $rows
  Shot $main 'main-default'
  $combo = Item $pg 730
  [void][W.U]::SendMessageW($combo, 0x014E, [IntPtr]1, [IntPtr]0)
  [void][W.U]::SendMessageW($pg, 0x111, [IntPtr](0x10000 -bor 730), $combo)
  Push $d 703; Start-Sleep -Milliseconds 600
  Check 'the light theme has kept its own color' (Back) 'EEFFFF'
  Shot $d 'color-light'
  Push $d 1; Stop-App
  $text = Get-Content $ini -Raw
  Check 'the INI has no fonts' ($text -match '\[Fonts\]') 'False'
  Check 'and no dark colors' ($text -match '\[Colors\.Dark\]') 'False'
  Check 'but the light one' (Ini 'Colors.Light' 'ListBg') '#FFFFEE'

  '3. the cursor row in the colors of the user'
  # Windows would paint it in its own; the light theme, where it always did.
  Start-App "[Colors.Light]`r`nListBg=#000080`r`nListText=#FFFFFF`r`nActiveBg=#008080`r`n" 'light'
  $s = [W.U]::GetDpiForWindow($main) / 96
  Check 'the cursor row' ([W.U]::Pixel($main, $l1, 120 * $s, 34 * $s)) '008080'
  Check 'the row below' ([W.U]::Pixel($main, $l1, 120 * $s, 54 * $s)) '000080'
  Shot $main 'main-navy'
  Stop-App

  '4. lines that cannot be used'
  Start-App "[Fonts]`r`nList=No Such Font Xyz,11`r`nMono=Consolas,500`r`n[Colors.Dark]`r`nNope=#000000`r`nListBg=red`r`n"
  Check 'the app runs' $p.HasExited 'False'
  Check 'in the built-in background' (Back) '191919'
  Open-Config 2; $pg = Page $d
  Check 'a font that is not installed is the default font' (Field $pg 760) "$uiFont - report.pdf"
  Check 'a size of 500 is the default font' (Field $pg 763) 'Consolas, 10 pt - fn main() {}'
  Push $d 2; Stop-App
} finally {
  if ($p -and -not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
