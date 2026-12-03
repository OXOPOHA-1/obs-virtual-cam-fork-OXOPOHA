<#
.SYNOPSIS
    Builds OBS Virtual Camera and its release packages.

.DESCRIPTION
    1. Runs the tests (skip with -SkipTests).
    2. Builds the OBS plugin (64-bit) and the DirectShow camera (64-bit and 32-bit).
    3. Lays the files out under dist\payload exactly as they sit inside the OBS folder.
    4. Builds the setup program with that payload embedded.
    5. Writes dist\OBS-VirtualCam-Setup-<version>.exe, a zip for manual installation
       and SHA256SUMS.txt.

    Requires Rust (stable, MSVC toolchain) with the i686-pc-windows-msvc target:
        rustup target add i686-pc-windows-msvc
#>
param([switch]$SkipTests)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

function Invoke-Cargo {
    & cargo @args
    if ($LASTEXITCODE -ne 0) { throw "cargo $($args -join ' ') failed" }
}

$version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
Write-Host "OBS Virtual Camera $version" -ForegroundColor Cyan

if (-not $SkipTests) {
    Invoke-Cargo test --workspace --release
}

Invoke-Cargo build --release -p obs-plugin -p dshow-source
Invoke-Cargo build --release -p dshow-source --target i686-pc-windows-msvc

$dist = Join-Path $root 'dist'
$payload = Join-Path $dist 'payload'
if (Test-Path $payload) { Remove-Item $payload -Recurse -Force }
$layout = @{
    'target\release\obs_virtualcam.dll'                          = 'obs-plugins\64bit\obs-virtualcam.dll'
    'target\release\obs_virtualsource.dll'                       = 'bin\64bit\obs-virtualsource.dll'
    'target\i686-pc-windows-msvc\release\obs_virtualsource.dll'  = 'bin\32bit\obs-virtualsource.dll'
}
foreach ($source in $layout.Keys) {
    $destination = Join-Path $payload $layout[$source]
    New-Item -ItemType Directory -Force (Split-Path $destination -Parent) | Out-Null
    Copy-Item (Join-Path $root $source) $destination
}
$locale = Join-Path $payload 'data\obs-plugins\obs-virtualcam\locale'
New-Item -ItemType Directory -Force $locale | Out-Null
Copy-Item (Join-Path $root 'data\locale\*.ini') $locale

$env:VCAM_PAYLOAD = $payload
Invoke-Cargo build --release -p installer
Remove-Item Env:\VCAM_PAYLOAD

$setup = Join-Path $dist "OBS-VirtualCam-Setup-$version.exe"
Copy-Item (Join-Path $root 'target\release\obs-virtualcam-setup.exe') $setup -Force

# The zip is for people who prefer to copy files themselves, and for portable OBS.
$zip = Join-Path $dist "obs-virtualcam-$version-windows.zip"
$staging = Join-Path $dist 'zip'
if (Test-Path $staging) { Remove-Item $staging -Recurse -Force }
Copy-Item $payload $staging -Recurse
Copy-Item (Join-Path $root 'LICENSE'), (Join-Path $root 'NOTICE'), (Join-Path $root 'package\README.txt') $staging
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $staging '*') -DestinationPath $zip -CompressionLevel Optimal
Remove-Item $staging -Recurse -Force

$sums = Get-ChildItem $dist -File | Where-Object { $_.Extension -in '.exe', '.zip' } | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
# Unix line endings, so `sha256sum -c SHA256SUMS.txt` works everywhere.
[IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"), [Text.Encoding]::ASCII)

Write-Host ''
Get-ChildItem $dist -File | ForEach-Object { '{0,10:N0} bytes  {1}' -f $_.Length, $_.Name } | Write-Host
