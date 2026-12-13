# Viewer Markdown smoke test: a .md file opens rendered (what Ctrl+A, Ctrl+C copies is the
# text as shown), a drag selects in it, M shows the raw text and back, H to hex and back keeps
# the view, and a narrower window wraps the paragraphs again. The clipboard's text is put back;
# with something other than text on it nothing is tested. Uses target\m4\release; files only in
# %TEMP%\sc-smoke-vmd. With -Shots <folder> it saves pictures of the viewer there.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-vmd'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
$long = (@('word') * 20) -join ' '
$md = "# Title`n`nSome **bold** text.`n`n- one`n- two`n`n$long`n`n| A | B |`n|---|---|`n| 1 | 2 |`n"
[IO.File]::WriteAllText("$t\p\a.md", $md)
$hadIni = Test-Path $ini
if (Test-Path "$ini.bak") { throw "$ini.bak exists, left by an interrupted run: put it back as $ini or delete it, then run again" }
if ($hadIni) { Copy-Item $ini "$ini.bak" }
@"
[Theme]
Mode=dark

[LeftTabs]
Count=1
Active=0
Tab0=$t\p
Tab0Cursor=a.md

[RightTabs]
Count=1
Active=0
Tab0=$t\q
"@ | Set-Content $ini -Encoding utf8

Add-Type -ReferencedAssemblies System.Drawing -Namespace W -Name U -UsingNamespace System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool on);
[DllImport("user32.dll")] public static extern bool GetKeyboardState(byte[] s);
[DllImport("user32.dll")] public static extern bool SetKeyboardState(byte[] s);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint f);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
public struct RECT { public int L, T, R, B; }
public static void Shot(IntPtr h, string file) {
  RECT r; GetWindowRect(h, out r);
  using (Bitmap b = new Bitmap(r.R - r.L, r.B - r.T)) {
    using (Graphics g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
    b.Save(file, System.Drawing.Imaging.ImageFormat.Png);
  }
}
public static int ClientWidth(IntPtr h) { RECT r; GetClientRect(h, out r); return r.R - r.L; }
// A key with Ctrl or Shift held, as far as that window's thread can tell: nothing is typed.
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
  if ("$got" -ceq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Shot($name) { if ($Shots) { [W.U]::Shot($v, (Join-Path $Shots "$name.png")) } }
# The place of column $col in row $row: Consolas, 7 by 15 pixels at 96 DPI.
function At($row, $col) { $x = [int](4 + $col * $cw); $y = [int](2 + ($row + 0.5) * $chh); [IntPtr](($y -shl 16) -bor $x) }
function Drag($r0, $c0, $r1, $c1) {
  [void][W.U]::SendMessageW($v, 0x201, [IntPtr]1, (At $r0 $c0)); [void][W.U]::SendMessageW($v, 0x200, [IntPtr]1, (At $r1 $c1))
  [void][W.U]::SendMessageW($v, 0x202, [IntPtr]0, (At $r1 $c1)); Start-Sleep -Milliseconds 200
}
function Key($vk) { [void][W.U]::SendMessageW($v, 0x100, [IntPtr]$vk, [IntPtr]0); Start-Sleep -Milliseconds 200 }
function Copied() { Set-Clipboard -Value 'nothing'; [W.U]::KeyWith($v, 0x43, 0x11); Start-Sleep -Milliseconds 300; "$(Get-Clipboard -Raw)" }
function CopiedAll() { [W.U]::KeyWith($v, 0x41, 0x11); Start-Sleep -Milliseconds 200; Copied }
# Box drawing and bullets by code: this file is read in the ANSI code page.
function C($code) { [string][char]$code }
$h = C 0x2500; $bar = C 0x2502
$rendered = (@(
  'Title', ((C 0x2550) * 5), '', 'Some bold text.', '',
  "$(C 0x2022) one", "$(C 0x2022) two", '', $long, '',
  "$(C 0x250C)$($h * 3)$(C 0x252C)$($h * 3)$(C 0x2510)",
  "$bar A $bar B $bar",
  "$(C 0x251C)$($h * 3)$(C 0x253C)$($h * 3)$(C 0x2524)",
  "$bar 1 $bar 2 $bar",
  "$(C 0x2514)$($h * 3)$(C 0x2534)$($h * 3)$(C 0x2518)"
) -join "`r`n") + "`r`n"
$raw = $md -replace "`n", "`r`n"

Add-Type -AssemblyName System.Windows.Forms
$data = [Windows.Forms.Clipboard]::GetDataObject()
$hasText = [Windows.Forms.Clipboard]::ContainsText()
$empty = -not $data -or @($data.GetFormats()).Count -eq 0
$canCopy = $hasText -or $empty
$oldClip = if ($hasText) { Get-Clipboard -Raw } else { $null }
if (-not $canCopy) { 'not tested: the clipboard holds something other than text'; exit 0 }

$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  [void][W.U]::PostMessageW($l1, 0x100, [IntPtr]0x72, [IntPtr]0)
  $v = [IntPtr]::Zero
  for ($i = 0; $i -lt 30 -and $v -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $v = [W.U]::FindWindowExW([IntPtr]::Zero, [IntPtr]::Zero, 'RustCommander.Viewer', $N) }
  if ($v -eq [IntPtr]::Zero) { throw 'no viewer' }
  Start-Sleep -Milliseconds 500
  $s = [W.U]::GetDpiForWindow($v) / 96; $cw = 7 * $s; $chh = 15 * $s
  Shot 'rendered'
  Check 'a .md file opens rendered' (CopiedAll) $rendered
  Drag 3 5 3 9; Shot 'drag'
  Check 'a drag selects in the rendered text' (Copied) 'bold'
  Key 0x4D; Shot 'raw'
  Check 'M shows the raw text' (CopiedAll) $raw
  Key 0x48; Key 0x48
  Check 'H, H: back to the raw text' (CopiedAll) $raw
  Key 0x4D
  Check 'M again: rendered' (CopiedAll) $rendered
  Key 0x48; Key 0x48
  Check 'H, H: back to the rendered text' (CopiedAll) $rendered
  [void][W.U]::SetWindowPos($v, [IntPtr]::Zero, 0, 0, [int](300 * $s), [int](600 * $s), 0x16)
  Start-Sleep -Milliseconds 400; Shot 'narrow'
  $cols = [math]::Floor(([W.U]::ClientWidth($v) - 4 * $s) / $cw)
  $lines = (CopiedAll) -split "`r`n"
  $wide = @($lines | Where-Object { $_.Length -gt $cols -and -not $_.StartsWith($bar) -and $_ -notmatch "^[$(C 0x250C)$(C 0x251C)$(C 0x2514)]" })
  Check "a narrow window wraps to $cols columns" $wide.Count 0
  Check 'the paragraph takes more lines' ($lines.Count -gt ($rendered -split "`r`n").Count) 'True'
  Check 'still rendered' $lines[0] 'Title'
  Check 'still running' $p.HasExited 'False'
} finally {
  if ($null -ne $oldClip) { Set-Clipboard -Value $oldClip } else { [Windows.Forms.Clipboard]::Clear() }
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
