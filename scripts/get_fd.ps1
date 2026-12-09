# Downloads a pinned official fd release (github.com/sharkdp/fd) for Windows x64 into
# target\tools\fd, for the benchmarks. Nothing is installed system-wide; delete the folder
# to remove it.
#
# The release and the SHA-256 of its zip are pinned: a file that does not match is deleted
# before it is unpacked or run. To move to a newer fd, change both values; GitHub shows the
# asset's digest on the release page and in its API ("digest": "sha256:...").
$ErrorActionPreference = 'Stop'
$tag = 'v10.5.2'
$sha256 = '7edac75ef96b7e9a01ebb251a21ee86ea365a09adcfb865f1ec3346a906153b6'

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
Set-Location (Split-Path $PSScriptRoot -Parent)
$dest = 'target\tools\fd'
New-Item -ItemType Directory $dest -Force | Out-Null
$name = "fd-$tag-x86_64-pc-windows-msvc.zip"
$url = "https://github.com/sharkdp/fd/releases/download/$tag/$name"
$zip = Join-Path $dest $name
"release: $tag; url: $url"
Invoke-WebRequest $url -OutFile $zip -UseBasicParsing -Headers @{ 'User-Agent' = 'sc-bench' }

$actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actual -ne $sha256) {
    Remove-Item $zip -Force
    throw "SHA-256 mismatch for $name`n  expected $sha256`n  got      $actual`nThe download was deleted."
}
"sha256: $actual (matches)"

Expand-Archive $zip -DestinationPath $dest -Force
$fd = Get-ChildItem $dest -Recurse -Filter fd.exe | Select-Object -First 1
"fd: $($fd.FullName)"
$sig = Get-AuthenticodeSignature $fd.FullName
"signature: $($sig.Status) $($sig.SignerCertificate.Subject)"
& $fd.FullName --version
