# Single-thread comparison: fd -j 1 vs our search with 1 thread (read-only).
Set-Location (Split-Path $PSScriptRoot -Parent)
$fd = (Get-ChildItem 'target\tools\fd' -Recurse -Filter fd.exe | Select-Object -First 1).FullName
$out = Join-Path $env:TEMP 'sc-fd-out.txt'
$sw = [Diagnostics.Stopwatch]::StartNew()
cmd /c "`"$fd`" -u -g *.dll -j 1 C:\ > `"$out`" 2>nul"
"fd -j 1 : $([math]::Round($sw.Elapsed.TotalSeconds,2)) s"
Remove-Item $out -ErrorAction SilentlyContinue
& 'target\m4\release\examples\search_bench.exe' 'C:\' '*.dll' 1 | Select-Object -First 1
