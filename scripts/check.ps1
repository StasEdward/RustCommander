# Local check: clippy (deny warnings) + all tests. Usage: powershell -File scripts\check.ps1
$ErrorActionPreference = 'Continue'
Set-Location (Split-Path $PSScriptRoot -Parent)
$env:CARGO_TERM_COLOR = 'never'
cmd /c "cargo clippy --workspace --all-targets -- -D warnings 2>&1" | Select-String -Pattern '^(error|warning)|-->|Finished' | Select-Object -First 40
"clippy exit: $LASTEXITCODE"
cmd /c "cargo test --workspace 2>&1" | Select-String -Pattern 'test result|FAILED|panicked|^error|failures:' | Select-Object -First 40
"test exit: $LASTEXITCODE"
