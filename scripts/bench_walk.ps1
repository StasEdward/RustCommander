Set-Location (Split-Path $PSScriptRoot -Parent)
$env:CARGO_TERM_COLOR = 'never'
cmd /c "cargo build --release --target-dir target\m4 -p sc-core --example walk_exp 2>&1" | Select-Object -Last 1
$x = 'target\m4\release\examples\walk_exp.exe'
foreach ($a in @(@(8,'local'), @(8,'ours'), @(4,'local'), @(16,'local'), @(32,'local'))) { & $x 'C:\' $a[0] $a[1] }
