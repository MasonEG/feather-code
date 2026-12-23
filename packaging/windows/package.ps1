# Make the Windows .zip and installer from an already-built feather-code.exe.
#
# usage: package.ps1 -Version 1.2.3 -BinDir target\release -OutDir dist
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$BinDir,
    [Parameter(Mandatory = $true)][string]$OutDir
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Native commands do not throw by themselves: check every exit code.
function Invoke-Native([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program failed with exit code $LASTEXITCODE"
    }
}

function Find-Iscc {
    $command = Get-Command 'iscc.exe' -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    foreach ($base in @(${env:ProgramFiles(x86)}, $env:ProgramFiles, $env:LOCALAPPDATA)) {
        if (-not $base) { continue }
        foreach ($sub in @('Inno Setup 6', 'Programs\Inno Setup 6')) {
            $path = Join-Path $base "$sub\ISCC.exe"
            if (Test-Path -LiteralPath $path) { return $path }
        }
    }
    return $null
}

if ($Version -notmatch '^(\d+(\.\d+){0,3})([-+][0-9A-Za-z.+-]+)?$') {
    throw "Version must look like 1.2.3 or 1.2.3-rc1: $Version"
}
$numericVersion = $Matches[1]

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$exe = (Resolve-Path -LiteralPath (Join-Path $BinDir 'feather-code.exe')).Path
$null = New-Item -ItemType Directory -Force -Path $OutDir
$out = (Resolve-Path -LiteralPath $OutDir).Path

$stage = Join-Path ([IO.Path]::GetTempPath()) ('feather-code-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $stage
try {
    Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'feather-code.exe')
    Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $stage 'LICENSE.txt')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'README.txt') -Destination $stage

    $zip = Join-Path $out "feather-code-$Version-windows-x86_64.zip"
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force

    $iscc = Find-Iscc
    if (-not $iscc) {
        Invoke-Native 'choco' @('install', 'innosetup', '--version=6.7.1', '--yes', '--no-progress')
        $iscc = Find-Iscc
        if (-not $iscc) { throw 'ISCC.exe not found after installing Inno Setup' }
    }
    Invoke-Native $iscc @(
        "/DAppVersion=$Version",
        "/DNumericVersion=$numericVersion",
        "/DStageDir=$stage",
        "/DOutDir=$out",
        (Join-Path $PSScriptRoot 'feather-code.iss')
    )

    $setup = Join-Path $out "feather-code-$Version-windows-x86_64-setup.exe"
    foreach ($file in @($zip, $setup)) {
        if (-not (Test-Path -LiteralPath $file)) { throw "missing output: $file" }
        Write-Host "created $file"
    }
}
finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}
