# Runs every UI smoke test, each in its own PowerShell process (their Add-Type names clash).
param([string[]]$Names = @('smoke_bar', 'smoke_menu', 'smoke_drives', 'smoke_shells', 'smoke_m5', 'smoke_copy', 'smoke_background', 'smoke_archive', 'smoke_rar', 'smoke_zipwrite', 'smoke_archivewrite', 'smoke_dirsort', 'smoke_compare', 'smoke_filecompare', 'smoke_viewer_markdown', 'smoke_viewer_picture', 'smoke_config', 'smoke_hotkeys', 'smoke_center', 'smoke_look', 'smoke_passwords', 'smoke_pack', 'smoke_multirename', 'smoke_open'))
foreach ($n in $Names) {
  "== $n"
  powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "$n.ps1") 2>&1
}
