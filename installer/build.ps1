# Builds the release valkyr.exe and packs it into dist\Valkyr-<version>.msi.
# Requires WiX 5 and Util extension:
#   dotnet tool install --global wix --version 5.0.2
#   wix extension add -g WixToolset.Util.wixext/5.0.2
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

cargo build --release
if ($LASTEXITCODE) { throw 'cargo build failed' }

$rawVersion = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"').Matches[0].Groups[1].Value
# WiX MSI Package Version only supports numeric Major.Minor.Patch(.Build) — strip any -pre/+build suffix.
$msiVersion = ($rawVersion -split '[-+]')[0]
New-Item -ItemType Directory -Force dist | Out-Null
$msi = "dist\Valkyr-$rawVersion.msi"

wix build installer\valkyr.wxs -ext WixToolset.Util.wixext -arch x64 -d "Version=$msiVersion" -d "Root=$root" -o $msi
if ($LASTEXITCODE) { throw 'wix build failed' }

Remove-Item "dist\Valkyr-$rawVersion.wixpdb" -ErrorAction SilentlyContinue
Write-Host "Built $msi"
