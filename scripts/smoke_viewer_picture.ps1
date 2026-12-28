# Viewer picture smoke test: F3 on pictures shows them (the colors on the screen are checked):
# a PNG with transparency, a large JPEG that its EXIF data turns upright, a GIF, an icon; F and
# a double click switch to the actual size, Home and End move there, H shows the bytes and back,
# and a broken picture opens as any other file. Uses target\m4\release; files only in
# %TEMP%\sc-smoke-vpic. With -Shots <folder> it saves pictures of the viewer there.
param([string]$Shots = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\RustCommander.exe"
$ini = "$root\target\m4\release\RustCommander.ini"
$t = Join-Path $env:TEMP 'sc-smoke-vpic'
Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$t\p", "$t\q" | Out-Null

Add-Type -AssemblyName System.Drawing
# A picture whose left half is $left and right half $right, saved as $format.
function Make($file, $w, $h, $left, $right, $format, $orientation = 0) {
  $b = New-Object Drawing.Bitmap $w, $h
  $g = [Drawing.Graphics]::FromImage($b)
  $g.Clear([Drawing.Color]::FromName($right)); $g.SetClip((New-Object Drawing.Rectangle 0, 0, ($w / 2), $h)); $g.Clear([Drawing.Color]::FromName($left)); $g.Dispose()
  if ($orientation) {
    $item = [Runtime.Serialization.FormatterServices]::GetUninitializedObject([Drawing.Imaging.PropertyItem])
    $item.Id = 274; $item.Type = 3; $item.Len = 2; $item.Value = [byte[]]($orientation, 0); $b.SetPropertyItem($item)
  }
  $b.Save($file, [Drawing.Imaging.ImageFormat]::$format); $b.Dispose()
}
Make "$t\p\a.png" 200 100 'Red' 'Transparent' 'Png'
Make "$t\p\b.jpg" 6000 4000 'Blue' 'Lime' 'Jpeg' 6
Make "$t\p\c.gif" 300 200 'Lime' 'Red' 'Gif'
# An icon of two sizes, the small one first: 16 x 16 red, 64 x 64 blue (PNGs in an ICO).
Make "$t\16.png" 16 16 'Red' 'Red' 'Png'; Make "$t\64.png" 64 64 'Blue' 'Blue' 'Png'
$small = [IO.File]::ReadAllBytes("$t\16.png"); $large = [IO.File]::ReadAllBytes("$t\64.png")
$m = New-Object IO.MemoryStream; $o = New-Object IO.BinaryWriter $m
$o.Write([uint16]0); $o.Write([uint16]1); $o.Write([uint16]2)
$at = 6 + 2 * 16
foreach ($i in @(16, $small), @(64, $large)) {
  $o.Write([byte]$i[0]); $o.Write([byte]$i[0]); $o.Write([uint16]0); $o.Write([uint16]1); $o.Write([uint16]32)
  $o.Write([uint32]$i[1].Length); $o.Write([uint32]$at); $at += $i[1].Length
}
$o.Write([byte[]]$small); $o.Write([byte[]]$large)
[IO.File]::WriteAllBytes("$t\p\d.ico", $m.ToArray())
[IO.File]::WriteAllBytes("$t\p\e.png", [byte[]](@(0x89, 0x50, 0x4E, 0x47, 0) + 1..200))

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
Tab0Cursor=a.png

[RightTabs]
Count=1
Active=0
Tab0=$t\q
"@ | Set-Content $ini -Encoding utf8

Add-Type -ReferencedAssemblies System.Drawing -Namespace W -Name U -UsingNamespace System.Drawing -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr c);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint f);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
public struct RECT { public int L, T, R, B; }
// What the window shows, without its frame.
public static Bitmap Shot(IntPtr h) {
  RECT r; GetClientRect(h, out r);
  Bitmap b = new Bitmap(r.R, r.B);
  using (Graphics g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); PrintWindow(h, dc, 3); g.ReleaseHdc(dc); }
  return b;
}
'@
[void][W.U]::SetProcessDpiAwarenessContext([IntPtr](-4))
$N = [NullString]::Value
$script:bad = 0
function Check($what, $got, $want) {
  if ("$got" -eq "$want") { "ok    $what" } else { $script:bad++; "FAIL  $what`: got '$got', want '$want'" }
}
function Viewer() {
  $h = [IntPtr]::Zero
  while (($h = [W.U]::FindWindowExW([IntPtr]::Zero, $h, 'RustCommander.Viewer', $N)) -ne [IntPtr]::Zero) {
    [uint32]$owner = 0; [void][W.U]::GetWindowThreadProcessId($h, [ref]$owner)
    if ($owner -eq $p.Id) { return $h }
  }
  [IntPtr]::Zero
}
# Closes the viewer, moves the panel's cursor $down rows and opens the file there.
function Open($down) {
  if ($script:v) { Key 0x1B; for ($i = 0; $i -lt 30 -and (Viewer) -ne [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 50 } }
  for ($i = 0; $i -lt $down; $i++) { [void][W.U]::SendMessageW($l1, 0x100, [IntPtr]0x28, [IntPtr]0) }
  $clock = [Diagnostics.Stopwatch]::StartNew()
  [void][W.U]::PostMessageW($l1, 0x100, [IntPtr]0x72, [IntPtr]0)
  do { Start-Sleep -Milliseconds 10; $script:v = Viewer } while ($script:v -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 5000)
  if ($script:v -eq [IntPtr]::Zero) { throw 'no viewer opened' }
  # Two photos' worth of time: a large one is shown when it is decoded.
  Start-Sleep -Milliseconds 1200
}
function Key($vk) { [void][W.U]::PostMessageW($v, 0x100, [IntPtr]$vk, [IntPtr]0); Start-Sleep -Milliseconds 300 }
# The color $dx, $dy pixels from the middle of the picture area, by name.
function At($dx, $dy) {
  $b = [W.U]::Shot($v)
  $status = 20 * [int]($dpi / 96)
  $c = $b.GetPixel([int]($b.Width / 2 + $dx), [int](($b.Height - $status) / 2 + $dy)); $b.Dispose()
  $near = { param($r, $g, $b) [Math]::Abs($c.R - $r) + [Math]::Abs($c.G - $g) + [Math]::Abs($c.B - $b) -lt 30 }
  if (& $near 255 0 0) { 'red' } elseif (& $near 0 255 0) { 'green' } elseif (& $near 0 0 255) { 'blue' }
  elseif (& $near 255 255 255) { 'white' } elseif (& $near 216 216 216) { 'gray' } else { "$($c.R),$($c.G),$($c.B)" }
}
function Shot($name) { if ($Shots) { $b = [W.U]::Shot($v); $b.Save((Join-Path $Shots "$name.png")); $b.Dispose() } }

$p = $null
try {
  $p = Start-Process $exe -PassThru
  Start-Sleep 2; $p.Refresh(); $main = $p.MainWindowHandle
  $l1 = [W.U]::FindWindowExW($main, [IntPtr]::Zero, 'SysListView32', $N)
  Add-Type -Namespace W -Name D -MemberDefinition '[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);'
  $dpi = [W.D]::GetDpiForWindow($main)

  Open 0; Shot 'png'
  Check 'PNG: its left half' (At -50 0) 'red'
  Check 'PNG: a checkerboard behind the transparent half' ((At 50 0) -in 'white', 'gray') 'True'
  Check 'PNG: not enlarged' ((At -110 0) -notin 'red', 'white', 'gray') 'True'

  Open 1; Shot 'jpeg'
  Check 'JPEG: turned upright, the top' (At 0 -100) 'blue'
  Check 'JPEG: and the bottom' (At 0 100) 'green'
  Key 0x46; Shot 'jpeg_actual'
  Check 'F: the middle at the actual size' "$(At -300 -100) $(At -300 100)" 'blue green'
  Key 0x24; Check 'Home: the top' (At 0 200) 'blue'
  Key 0x23; Check 'End: the bottom' (At 0 -200) 'green'
  Key 0x48; Shot 'jpeg_hex'
  Check 'H: its bytes' ((At 0 -200) -notin 'blue', 'green') 'True'
  Key 0x48; Check 'H: the same place again' (At 0 -200) 'green'
  Key 0x46; Check 'F: all of it again' "$(At 0 -100) $(At 0 100)" 'blue green'
  [void][W.U]::SetWindowPos($v, [IntPtr]::Zero, 0, 0, 500, 400, 0x16); Start-Sleep -Milliseconds 500; Shot 'jpeg_small'
  Check 'a smaller window: still all of it' "$(At 0 -60) $(At 0 60)" 'blue green'

  Open 1; Shot 'gif'; Check 'GIF' "$(At -50 0) $(At 50 0)" 'green red'
  Open 1; Shot 'ico'; Check 'icon: the larger picture' "$(At 0 0) $(At 25 25)" 'blue blue'
  Open 1; Shot 'broken'; Check 'a broken picture opens' ((Viewer) -ne [IntPtr]::Zero) 'True'
  Key 0x1B; $script:v = $null
  Check 'Esc closes' ((Viewer) -eq [IntPtr]::Zero) 'True'
  Check 'still running' $p.HasExited 'False'
} finally {
  if ($p -and -not $p.HasExited) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(4000)) { $p.Kill() } }
  if ($hadIni) { Move-Item "$ini.bak" $ini -Force } else { Remove-Item $ini -ErrorAction SilentlyContinue }
  Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:bad) { "$script:bad FAILED"; exit 1 } else { 'all ok' }
