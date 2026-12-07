# Thread scaling of the name search on C:\ (warm cache, read-only).
Set-Location (Split-Path $PSScriptRoot -Parent)
$env:CARGO_TERM_COLOR = 'never'
cmd /c "cargo build --release --target-dir target\m4 -p sc-core --example search_bench 2>&1" | Select-Object -Last 1
$bench = 'target\m4\release\examples\search_bench.exe'
foreach ($n in 8, 4, 8, 16, 32) { "threads $n"; & $bench 'C:\' '*.dll' $n | Select-Object -First 1 }
