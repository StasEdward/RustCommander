# Menu + TC typing smoke test. Typing in the panel goes to the command line; menu
# commands posted as WM_COMMAND: hidden files toggle, select group (dialog), select all,
# copy names (clipboard text is saved and restored), change attributes (dialog),
# desktop + go back, swap panels, target = source, sort, dark toggle.
# Uses target\m4\release; files only in %TEMP%\sc-smoke-menu.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-menu'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p\sub1", "$t\q" | Out-Null
'a' | Set-Content "$t\p\a.txt"; 'b' | Set-Content "$t\p\b.log"; 'c' | Set-Content "$t\p\c.txt"
'h' | Set-Content "$t\p\hid.txt"; (Get-Item "$t\p\hid.txt").Attributes = 'Hidden'
'q' | Set-Content "$t\q\only.dat"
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
"@ | Set-Content $ini
$oldClip = Get-Clipboard -Raw -ErrorAction SilentlyContinue

Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendText(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")] public static extern IntPtr SendSb(IntPtr h, uint m, IntPtr w, System.Text.StringBuilder l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h);
[DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr m);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr d, int id);
'@
$N = [NullString]::Value
function Rows($l) { [int][W.U]::SendMessageW($l, 0x1004, [IntPtr]0, [IntPtr]0) }
function Key($h, $vk) { [void][W.U]::PostMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]0) }
function Char($h, $c) { [void][W.U]::PostMessageW($h, 0x102, [IntPtr][int][char]$c, [IntPtr]0) }
function Cmd($main, $id) { [void][W.U]::PostMessageW($main, 0x111, [IntPtr]$id, [IntPtr]0); Start-Sleep -Milliseconds 400 }
function Text($h) { $sb = New-Object Text.StringBuilder 1024; [void][W.U]::SendSb($h, 0x0D, [IntPtr]1024, $sb); $sb.ToString() }
function Dialog($title) {
  for ($i = 0; $i -lt 30; $i++) { $d = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, '#32770', $title); if ($d -ne [IntPtr]::Zero) { return $d }; Start-Sleep -Milliseconds 100 }
  return [IntPtr]::Zero
}
function Clip() { Start-Sleep -Milliseconds 300; ((Get-Clipboard -Raw) -replace "`r`n", ',').Replace($t, '%T') }

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  $l2 = [W.U]::FindWindowExW($main, $l1, 'SysListView32', $N)
  $combo = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'ComboBox', $N)
  "menu bar items: $([W.U]::GetMenuItemCount([W.U]::GetMenu($main))) (expect 6)"
  "left rows: $(Rows $l1) (expect 6: .. sub1 a b c hid)"

  # TC typing: characters go to the command line; Space appends when it has text; Backspace edits.
  Char $l1 'x'; Start-Sleep -Milliseconds 200; "typed x -> cmd '$(Text $combo)'"
  Key $l1 0x08; Start-Sleep -Milliseconds 200; "Backspace -> cmd '$(Text $combo)' (expect empty)"
  Char $l1 'c'; Char $l1 'd'; Key $l1 0x20; foreach ($c in 's','u','b','1') { Char $l1 $c }
  Start-Sleep -Milliseconds 300; "typed -> cmd '$(Text $combo)' (expect 'cd sub1')"
  Key $l1 0x0D; Start-Sleep -Milliseconds 700; "Enter -> rows $(Rows $l1) (expect 1)"
  Cmd $main 1013; Start-Sleep -Milliseconds 400; "Go Back -> rows $(Rows $l1) (expect 6)"

  # Hidden files toggle.
  Cmd $main 1026; "hidden off -> rows $(Rows $l1) (expect 5)"
  Cmd $main 1026; "hidden on -> rows $(Rows $l1) (expect 6)"

  # Select group *.txt via the dialog, copy names.
  Key $l1 0x6B
  $d = Dialog 'Select Group'; "select group dialog: $($d -ne [IntPtr]::Zero)"
  if ($d -ne [IntPtr]::Zero) {
    [void][W.U]::SendText([W.U]::GetDlgItem($d, 100), 0x0C, [IntPtr]0, '*.txt')
    [void][W.U]::PostMessageW([W.U]::GetDlgItem($d, 1), 0xF5, [IntPtr]0, [IntPtr]0); Start-Sleep -Milliseconds 400
  }
  Cmd $main 1010; "names after Num+ *.txt: $(Clip) (expect a.txt,c.txt,hid.txt)"
  Cmd $main 1007; Cmd $main 1006; Cmd $main 1011; "paths after Select All: $(Clip)"
  Cmd $main 1007

  # Change attributes of b.log (row 3): set Hidden.
  Key $l1 0x24; Key $l1 0x28; Key $l1 0x28; Key $l1 0x28; Start-Sleep -Milliseconds 300
  Cmd $main 1000
  $d = Dialog 'Change Attributes'; "attributes dialog: $($d -ne [IntPtr]::Zero)"
  if ($d -ne [IntPtr]::Zero) {
    [void][W.U]::SendMessageW([W.U]::GetDlgItem($d, 311), 0xF5, [IntPtr]0, [IntPtr]0)
    [void][W.U]::PostMessageW([W.U]::GetDlgItem($d, 1), 0xF5, [IntPtr]0, [IntPtr]0); Start-Sleep 1
  }
  "b.log attributes: $((Get-Item -Force "$t\p\b.log").Attributes)"

  # Desktop and back; swap; target = source; sort; dark toggle.
  Cmd $main 1018; Start-Sleep -Milliseconds 500; $dr = Rows $l1; Cmd $main 1013; Start-Sleep -Milliseconds 500
  "desktop rows $dr; back -> rows $(Rows $l1) (expect 6)"
  Cmd $main 1019; Start-Sleep -Milliseconds 600; "swap -> left $(Rows $l1) (expect 2), right $(Rows $l2) (expect 6)"
  Cmd $main 1020; Start-Sleep -Milliseconds 600; "target=source -> right $(Rows $l2) (expect 2)"
  Cmd $main 1024; Cmd $main 1025; Cmd $main 1021
  Cmd $main 1029; $m1 = (Get-Content $ini | Select-String '^Mode=') -join ''
  Cmd $main 1029; $m2 = (Get-Content $ini | Select-String '^Mode=') -join ''
  $p.Refresh(); "dark toggle: $m1 then $m2; alive $(-not $p.HasExited)"
  $c1 = $p.TotalProcessorTime; Start-Sleep 3; $p.Refresh()
  "idle cpu 3s: $(($p.TotalProcessorTime - $c1).TotalMilliseconds) ms"
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited) code $($p.ExitCode)"
  if ($oldClip) { Set-Clipboard -Value $oldClip } else { Set-Clipboard -Value ' ' }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -Force -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
  "ini and clipboard text restored; temp folder removed"
}
