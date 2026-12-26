<#
.SYNOPSIS
Builds Soltex, its installer and the portable zip into dist\.

.DESCRIPTION
Needs Rust (https://rustup.rs) and Inno Setup 6. ISCC.exe is taken from the ISCC environment variable (see
get-inno-setup.ps1) or from its usual folder. With -SkipInstaller only the program folder and the zip are made.
#>
[CmdletBinding()]
param([switch] $SkipInstaller)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $metadata = cargo metadata --no-deps --locked --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE) { throw 'cargo metadata failed.' }
    $version = ($metadata.packages | Where-Object name -eq 'soltex-app').version

    # Panic messages name source files. Without this they would hold the folders of whoever built it.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $flags = @($env:RUSTFLAGS -split ' ' | Where-Object { $_ }) + "--remap-path-prefix=$env:USERPROFILE=~", "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$root=soltex", "--remap-path-prefix=$($metadata.target_directory)=target"
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f

    cargo build --release --locked -p soltex-app -p soltex-taskbar-helper -p soltex-cooling-helper
    if ($LASTEXITCODE) { throw 'The build failed.' }

    $dist = Join-Path $root 'dist'
    $name = "Soltex-$version-win-x64"
    $app = Join-Path $dist $name
    if (Test-Path -LiteralPath $app) { Remove-Item -LiteralPath $app -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $app | Out-Null
    $built = Join-Path $metadata.target_directory 'release'
    foreach ($file in 'Soltex.exe', 'SoltexTaskbar.dll', 'SoltexCoolingHelper.exe') {
        Copy-Item -LiteralPath (Join-Path $built $file) -Destination $app
    }
    Copy-Item -LiteralPath 'LICENSE' -Destination (Join-Path $app 'LICENSE.txt')
    Copy-Item -LiteralPath 'THIRD-PARTY-NOTICES.txt', 'installer\README.txt' -Destination $app

    $zip = "$app.zip"
    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
    Compress-Archive -LiteralPath $app -DestinationPath $zip
    Write-Host "Zip: $zip"

    if (-not $SkipInstaller) {
        $iscc = if ($env:ISCC) { $env:ISCC } else { Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe' }
        if (-not (Test-Path -LiteralPath $iscc)) { throw 'Inno Setup 6 was not found. Run installer\get-inno-setup.ps1, or pass -SkipInstaller.' }
        & $iscc /Qp "/DAppDir=$app" "/DAppVersion=$version" "/DOutputDir=$dist" installer\soltex.iss
        if ($LASTEXITCODE) { throw "ISCC failed: $LASTEXITCODE" }
        Write-Host "Installer: $(Join-Path $dist "$name-setup.exe")"
    }
}
finally { Pop-Location }
