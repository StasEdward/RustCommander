# Viewer selection smoke test: drag over two lines, double click on a word, Ctrl+A, and what
# Ctrl+C puts on the clipboard, in text and in hex. The clipboard's text is put back; with
# something other than text on it the copying is not tested. Uses target\m4\release; files
# only in %TEMP%\sc-smoke-vsel. With -Shots <folder> it saves pictures of the viewer there.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-vsel'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null
$word = [string]::new([char[]](0x43F, 0x440, 0x438, 0x432, 0x435, 0x442))
[IO.File]::WriteAllText("$t\p\a.txt", "first line`nsecond $word x`n`tthird`n")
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
Tab0Cursor=a.txt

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
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
public struct RECT { public int L, T, R, B; }
public static void Shot(IntPtr h, string file) {
  RECT r; GetWindowRect(h, out r);
  using (Bitmap b = new Bitmap(r.R - r.L, r.B - r.T)) {
    using (Graphics g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
    b.Save(file, System.Drawing.Imaging.ImageFormat.Png);
  }
}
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
function Copied() { Set-Clipboard -Value 'nothing'; [W.U]::KeyWith($v, 0x43, 0x11); Start-Sleep -Milliseconds 300; "$(Get-Clipboard -Raw)" }

Add-Type -AssemblyName System.Windows.Forms
$data = [Windows.Forms.Clipboard]::GetDataObject()
$hasText = [Windows.Forms.Clipboard]::ContainsText()
$empty = -not $data -or @($data.GetFormats()).Count -eq 0
$canCopy = $hasText -or $empty
$oldClip = if ($hasText) { Get-Clipboard -Raw } else { $null }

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
  Drag 0 6 1 6; Shot 'drag'
  if ($canCopy) { Check 'a drag over two lines' (Copied) "line`r`nsecond" }
  Shot 'copied'
  [void][W.U]::SendMessageW($v, 0x203, [IntPtr]1, (At 1 8.2)); Start-Sleep -Milliseconds 200; Shot 'word'
  if ($canCopy) { Check 'a double click selects the word' (Copied) $word }
  Drag 0 0 0 0
  if ($canCopy) { Check 'a click selects nothing' (Copied) 'nothing' }
  [W.U]::KeyWith($v, 0x27, 0x10); [W.U]::KeyWith($v, 0x27, 0x10)
  if ($canCopy) { Check 'Shift+Right twice' (Copied) 'fi' }
  [W.U]::KeyWith($v, 0x41, 0x11); Start-Sleep -Milliseconds 200; Shot 'all'
  if ($canCopy) { Check 'Ctrl+A' (Copied) "first line`r`nsecond $word x`r`n`tthird`r`n" }
  Drag 0 0 0 5; [void][W.U]::SendMessageW($v, 0x100, [IntPtr]0x48, [IntPtr]0); Start-Sleep -Milliseconds 200; Shot 'hex'
  if ($canCopy) { Check 'the selection stays in hex' (Copied) '66 69 72 73 74' }
  Drag 0 62 0 67
  if ($canCopy) { Check 'a drag over the characters in hex' (Copied) '66 69 72 73 74' }
  if (-not $canCopy) { 'copying not tested: the clipboard holds something other than text' }
  Check 'still running' $p.HasExited 'False'
} finally {
  if ($canCopy) { if ($null -ne $oldClip) { Set-Clipboard -Value $oldClip } else { [Windows.Forms.Clipboard]::Clear() } }
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
