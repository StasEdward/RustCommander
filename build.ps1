# Builds StasevCommander.exe (release, static CRT).
#
#   .\build.ps1            release build -> target\release\StasevCommander.exe
#   .\build.ps1 -Check     clippy (deny warnings) + tests first, then the release build
#   .\build.ps1 -Debug     debug build -> target\debug\StasevCommander.exe
#   .\build.ps1 -Run       start the exe after a successful build
#
# Needs Rust (rustup, stable) and Visual Studio Build Tools with "Desktop development with C++"
# (rc.exe from the Windows SDK embeds the manifest and icon). Works in Windows PowerShell 5.1.

param(
    [switch]$Check,
    [switch]$Debug,
    [switch]$Run
)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

function Invoke-Step([string]$Title, [string[]]$CargoArgs) {
    Write-Host ""
    Write-Host "==> $Title" -ForegroundColor Cyan
    Write-Host "    cargo $($CargoArgs -join ' ')" -ForegroundColor DarkGray
    & $script:cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) {
        Write-Host ""
        Write-Host "FAILED: $Title (exit code $LASTEXITCODE)" -ForegroundColor Red
        exit $LASTEXITCODE
    }
}

# cargo from PATH, or from the default rustup location if PATH was not refreshed yet.
$cmd = Get-Command cargo -ErrorAction SilentlyContinue
if ($cmd) {
    $script:cargo = $cmd.Source
} elseif (Test-Path "$env:USERPROFILE\.cargo\bin\cargo.exe") {
    $script:cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
} else {
    Write-Host "cargo not found. Install Rust from https://rustup.rs (stable, x86_64-pc-windows-msvc)," -ForegroundColor Red
    Write-Host "then open a new terminal and run this script again." -ForegroundColor Red
    exit 1
}

$started = Get-Date

if ($Check) {
    Invoke-Step 'Clippy' @('clippy', '--workspace', '--all-targets', '--', '-D', 'warnings')
    Invoke-Step 'Tests' @('test', '--workspace')
}

if ($Debug) {
    Invoke-Step 'Debug build' @('build', '-p', 'sc-app')
    $exe = Join-Path $PSScriptRoot 'target\debug\StasevCommander.exe'
} else {
    Invoke-Step 'Release build' @('build', '--release', '-p', 'sc-app')
    $exe = Join-Path $PSScriptRoot 'target\release\StasevCommander.exe'
}

if (-not (Test-Path $exe)) {
    Write-Host "Build reported success, but $exe is missing." -ForegroundColor Red
    exit 1
}

$item = Get-Item $exe
$secs = [int]((Get-Date) - $started).TotalSeconds
Write-Host ""
Write-Host ("OK: {0}" -f $item.FullName) -ForegroundColor Green
Write-Host ("    {0:N0} bytes, version {1}, {2} s" -f $item.Length, $item.VersionInfo.FileVersion, $secs)

if ($Run) {
    Start-Process -FilePath $exe
}
