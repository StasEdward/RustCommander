# F11 / F12: a cmd / PowerShell child process starts; the test closes the windows it opened.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = "$root\target\m4\release\StasevCommander.exe"
Add-Type -Namespace W -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
'@
function Children($id) { @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$id") }
$p = Start-Process $exe -PassThru
try {
  Start-Sleep 2; $p.Refresh()
  $l1 = [W.U]::FindWindowExW($p.MainWindowHandle, [IntPtr]::Zero, 'SysListView32', [NullString]::Value)
  foreach ($k in @(@(0x7A, 'F11'), @(0x7B, 'F12'))) {
    [void][W.U]::PostMessageW($l1, 0x100, [IntPtr]$k[0], [IntPtr]0); Start-Sleep 2
    $kids = Children $p.Id
    "$($k[1]): started $(($kids | ForEach-Object { $_.Name }) -join ',')"
    $kids | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  }
} finally {
  if (-not $p.HasExited) { [void]$p.CloseMainWindow(); Start-Sleep 2 }
  $p.Refresh(); "exited: $($p.HasExited)"
}
