# fd vs our search: name search *.dll over C:\, hidden files included, no ignore files (read-only).
Set-Location (Split-Path $PSScriptRoot -Parent)
$env:CARGO_TERM_COLOR = 'never'
cmd /c "cargo build --release --target-dir target\m4 -p sc-core --example search_bench 2>&1" | Select-Object -Last 1
$fd = (Get-ChildItem 'target\tools\fd' -Recurse -Filter fd.exe | Select-Object -First 1).FullName
$bench = 'target\m4\release\examples\search_bench.exe'
$out = Join-Path $env:TEMP 'sc-fd-out.txt'
function Fd($jobs) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  cmd /c "`"$fd`" -u -g *.dll -j $jobs C:\ > `"$out`" 2>nul"
  $s = $sw.Elapsed.TotalSeconds
  $n = (Get-Content $out | Measure-Object -Line).Lines
  "fd -j $jobs : $([math]::Round($s,2)) s, $n results"
}
Fd 32   # warm-up
Fd 32
Fd 8
& $bench 'C:\' '*.dll' 32 | Select-Object -First 1
& $bench 'C:\' '*.dll' 8 | Select-Object -First 1
Fd 32
Remove-Item $out -ErrorAction SilentlyContinue
