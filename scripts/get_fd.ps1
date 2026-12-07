# Downloads the latest official fd release (github.com/sharkdp/fd) for Windows x64 into
# target\tools\fd. Nothing is installed system-wide; delete the folder to remove it.
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
Set-Location (Split-Path $PSScriptRoot -Parent)
$dest = 'target\tools\fd'
New-Item -ItemType Directory $dest -Force | Out-Null
$rel = Invoke-RestMethod 'https://api.github.com/repos/sharkdp/fd/releases/latest' -Headers @{ 'User-Agent' = 'sc-bench' }
$asset = $rel.assets | Where-Object { $_.name -like '*x86_64-pc-windows-msvc.zip' } | Select-Object -First 1
"release: $($rel.tag_name); asset: $($asset.name); size: $($asset.size) bytes; url: $($asset.browser_download_url)"
if ($asset.browser_download_url -notlike 'https://github.com/sharkdp/fd/releases/download/*') { throw 'unexpected download URL' }
$zip = Join-Path $dest $asset.name
Invoke-WebRequest $asset.browser_download_url -OutFile $zip -UseBasicParsing -Headers @{ 'User-Agent' = 'sc-bench' }
"sha256: $((Get-FileHash $zip -Algorithm SHA256).Hash)"
if ($asset.digest) { "github digest: $($asset.digest)" }
Expand-Archive $zip -DestinationPath $dest -Force
$fd = Get-ChildItem $dest -Recurse -Filter fd.exe | Select-Object -First 1
"fd: $($fd.FullName)"
& $fd.FullName --version
$sig = Get-AuthenticodeSignature $fd.FullName
"signature: $($sig.Status) $($sig.SignerCertificate.Subject)"
