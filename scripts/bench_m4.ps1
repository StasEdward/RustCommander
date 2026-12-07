# M4 search benchmark: our search vs. single-threaded `dir /s /b` on the same drive (read-only).
Set-Location (Split-Path $PSScriptRoot -Parent)
$env:CARGO_TERM_COLOR = 'never'
"logical CPUs: $([Environment]::ProcessorCount)"
cmd /c "cargo build --release --target-dir target\m4 -p sc-core --example search_bench 2>&1" | Select-Object -Last 1
$bench = 'target\m4\release\examples\search_bench.exe'
"--- run 1 (may be cold cache) ---"
& $bench 'C:\' '*.dll'
"--- run 2 (warm) ---"
& $bench 'C:\' '*.dll'
"--- run 3, 1 thread ---"
& $bench 'C:\' '*.dll' 1
"--- baseline: dir C:\*.dll /s /b /a-d ---"
$t = [Diagnostics.Stopwatch]::StartNew()
$n = (cmd /c 'dir C:\*.dll /s /b /a-d 2>nul' | Measure-Object -Line).Lines
"dir: $([math]::Round($t.Elapsed.TotalSeconds,2)) s, $n lines"
