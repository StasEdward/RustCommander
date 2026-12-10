# Button bar smoke test: buttons from the INI, a click on a folder button and on a program
# button (parameters filled in), moving a button, hiding the bar, the editor, and the import
# of a Total Commander bar. Uses target\m4\release; files only in %TEMP%\sc-smoke-bbar.
# With -Shots <folder> it saves pictures of the window there.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-bbar'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\sub dir", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a b.txt"; 'b' | Set-Content "$t\p\b.log"
1..4 | ForEach-Object { "$_" | Set-Content "$t\sub dir\$_.txt" }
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
Tab0Cursor=a b.txt

[RightTabs]
Count=1
Active=0
Tab0=$t\q

[ButtonBar]
Show=1
Count=5
Cmd0=cd $t\sub dir
Cmd2=cmd.exe
Param2=/c echo [%P%N] [%T]> "$t\out.txt"
Run2=minimized
Cmd3=cm_RereadSource
Cmd4=notepad.exe
Tip4=Notepad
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
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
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
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function Cmd($main, $id) { [void][W.U]::PostMessageW($main, 0x111, [IntPtr]$id, [IntPtr]0); Start-Sleep -Milliseconds 500 }
function Mouse($msg, $x) { [void][W.U]::PostMessageW($bar, $msg, [IntPtr]1, [IntPtr](((14 * $dpi / 96) -shl 16) -bor [int]($x * $dpi / 96))) }
function Click($x) { Mouse 0x201 $x; Mouse 0x202 $x; Start-Sleep -Milliseconds 900 }
function Bar() { $h = @{}; $in = $false; foreach ($line in Get-Content $ini -Encoding utf8) { if ($line -match '^\[(.*)\]') { $in = $matches[1] -eq 'ButtonBar' } elseif ($in -and $line -match '^(\w+)=(.*)$') { $h[$matches[1]] = $matches[2] } }; $h }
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
function SetField($d, $id, $text) { [void][W.U]::SendText([W.U]::GetDlgItem($d, $id), 0x0C, [IntPtr]0, $text) }
function Field($d, $id) { $sb = New-Object Text.StringBuilder 2048; [void][W.U]::SendSb([W.U]::GetDlgItem($d, $id), 0x0D, [IntPtr]2048, $sb); $sb.ToString() }
function Push($d, $id) { [void][W.U]::PostMessageW($d, 0x111, [IntPtr]$id, [W.U]::GetDlgItem($d, $id)); Start-Sleep -Milliseconds 400 }

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $bar = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'RustCommander.ButtonBar', $N)
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $dpi = [W.U]::GetDpiForWindow($main)
  Check 'the bar is there' ([W.U]::IsWindowVisible($bar)) 'True'
  Shot $main 'bar'

  # Buttons at 4 (cd), 28 (separator), 37 (cmd), 61 (reread), 85 (notepad); 24 wide each.
  Click 49
  for ($i = 0; $i -lt 30 -and -not (Test-Path "$t\out.txt"); $i++) { Start-Sleep -Milliseconds 100 }
  Start-Sleep -Milliseconds 300
  # The echo text: the name has a space, so %P%N came in quotes.
  Check 'a program button fills in its parameters' (Get-Content "$t\out.txt" -Raw).Trim() "`"[$t\p\a b.txt]`" [$t\q\]"
  Click 16
  Check 'a folder button opens its folder' (Rows $l1) 5
  Click 32
  Check 'a separator does nothing' (Rows $l1) 5

  # Notepad (85..109) dragged in front of the first button.
  Mouse 0x201 97; Mouse 0x200 60; Mouse 0x200 8; Start-Sleep -Milliseconds 300; Shot $main 'moving'; Mouse 0x202 8
  Start-Sleep -Milliseconds 800
  $b = Bar
  Check 'the moved button is first' $b.Cmd0 'notepad.exe'
  Check 'the folder is second' $b.Cmd1 "cd $t\sub dir"
  Check 'moving started nothing' (Rows $l1) 5

  Cmd $main 1035; Check 'hidden' ([W.U]::IsWindowVisible($bar)) 'False'
  Check 'hidden is saved' (Bar).Show '0'
  Cmd $main 1035; Check 'shown again' ([W.U]::IsWindowVisible($bar)) 'True'

  # Editor: the first button gets another name; a new one; a new one left empty.
  Cmd $main 1036; $d = Dialog 'Button Bar'
  Check 'the editor shows the first button' (Field $d 510) 'notepad.exe'
  Check 'its tooltip' (Field $d 514) 'Notepad'
  SetField $d 514 'Editor'; SetField $d 513 'C:\Windows\System32\shell32.dll,3'
  Push $d 501; Check 'a new button is empty' (Field $d 510) ''
  SetField $d 510 'calc.exe'
  Push $d 502; Check 'a separator has no fields' ([W.U]::IsWindowEnabled([W.U]::GetDlgItem($d, 510))) 'False'
  Push $d 503
  Push $d 504
  Shot $d 'editor'
  Push $d 501
  Push $d 1
  Start-Sleep -Milliseconds 500
  $b = Bar
  Check 'OK keeps the buttons' "$($b.Cmd0)|$($b.Cmd1)|$($b.Cmd2)|$($b.Count)" "notepad.exe|cd $t\sub dir|calc.exe|6"

  Cmd $main 1036; $d = Dialog 'Button Bar'
  SetField $d 510 'changed.exe'; Push $d 2
  Check 'Cancel changes nothing' (Bar).Cmd0 $b.Cmd0

  # Import of the Total Commander bar of this computer, if there is one.
  if (Test-Path "$env:APPDATA\GHISLER\default.bar") {
    $before = [int](Bar).Count
    Cmd $main 1037; $d = Dialog 'Rust Commander'
    Shot $d 'import'
    Push $d 1; Start-Sleep 1
    $after = [int](Bar).Count
    "      imported: $before -> $after"
    Check 'buttons were imported' ($after -gt $before) 'True'
    Start-Sleep 1; Shot $main 'imported'
    Cmd $main 1037; $d = Dialog 'Rust Commander'; Shot $d 'import-again'; Push $d 2; Push $d 1
    Check 'a second import adds nothing' ([int](Bar).Count) $after
  }
  Cmd $main 1029; Start-Sleep -Milliseconds 500; Shot $main 'light'
  Cmd $main 1036; $d = Dialog 'Button Bar'; Start-Sleep 1; Shot $d 'editor-light'; Push $d 2
  Check 'still running' $p.HasExited 'False'
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
