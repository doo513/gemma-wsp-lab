# Install the independently maintained jevos-v5 on Windows x64.
# Downloads only official release assets, verifies SHA-256, and never overwrites
# an existing installation. Execution is CPU-only, bound to localhost by default.
param(
    [string]$TargetDir = (Join-Path $PSScriptRoot 'local-jev-windows')
)

$ErrorActionPreference = 'Stop'
$BaseUrl = 'https://github.com/feder-cr/jev/releases/download/jevos-v5'
$DownloadDir = Join-Path $PSScriptRoot 'local-jev-downloads'
$Files = @(
    @{
        Name = 'jev-windows-x64.zip'
        Sha256 = '6bbe5344aeb3beabf7b3fb50a459f6ba848e852d5ea192d945b97eed7db7f9eb'
    },
    @{
        Name = 'jevos-v5-openvino-int8.zip'
        Sha256 = '0a1159c31b9c2abc484af9c866cdcfe5279fdf592b368636625c5a795f970acc'
    }
)

if (Test-Path -LiteralPath $TargetDir) {
    throw "The target already exists. Refusing to overwrite: $TargetDir"
}

New-Item -ItemType Directory -Path $DownloadDir -Force | Out-Null
foreach ($File in $Files) {
    $Archive = Join-Path $DownloadDir $File.Name
    if (-not (Test-Path -LiteralPath $Archive)) {
        Write-Host "Downloading $($File.Name)..."
        Invoke-WebRequest -Uri "$BaseUrl/$($File.Name)" -OutFile $Archive
    }
    $Actual = (Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $File.Sha256) {
        throw "SHA-256 mismatch for $Archive. Stop; remove the invalid archive manually."
    }
    Write-Host "Verified $($File.Name)"
}

$Staging = Join-Path $PSScriptRoot ('jev-staging-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Staging | Out-Null
Expand-Archive -LiteralPath (Join-Path $DownloadDir 'jev-windows-x64.zip') -DestinationPath $Staging
$StageInstall = Join-Path $Staging 'jev'
if (-not (Test-Path -LiteralPath (Join-Path $StageInstall 'jev.exe'))) {
    throw 'The official executable archive did not have the expected jev/jev.exe layout.'
}
Expand-Archive -LiteralPath (Join-Path $DownloadDir 'jevos-v5-openvino-int8.zip') -DestinationPath $StageInstall
if (-not (Test-Path -LiteralPath (Join-Path $StageInstall 'model/openvino_model.bin'))) {
    throw 'The official model archive did not have the expected model/ layout.'
}

# Atomic directory move after checks; the destination must not exist.
if (Test-Path -LiteralPath $TargetDir) {
    throw "The target appeared during setup. Refusing to overwrite: $TargetDir"
}
Move-Item -LiteralPath $StageInstall -Destination $TargetDir
Write-Host "Installed to: $TargetDir"
Write-Host 'CPU-only Jev-like decision engine. Start with:'
Write-Host ('  cd "' + $TargetDir + '"')
Write-Host '  .\jev.exe serve --host 127.0.0.1 --port 8017 --threads 4'
Write-Host 'The verified download archives are retained in local-jev-downloads.'
