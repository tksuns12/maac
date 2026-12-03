param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Target,
    [Parameter(Mandatory = $true)][string]$BinaryPath,
    [Parameter(Mandatory = $true)][string]$OutDir
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -Path $BinaryPath -PathType Leaf)) {
    throw "MaaC Studio binary not found: $BinaryPath"
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDirAbs = (Resolve-Path $OutDir).Path

$ArchiveStem = "maac-studio-v$Version-$Target"
$StageRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("maac-studio-win-" + [System.Guid]::NewGuid().ToString("N"))
$BundleDir = Join-Path $StageRoot $ArchiveStem

try {
    New-Item -ItemType Directory -Force -Path $BundleDir | Out-Null

    Copy-Item -Path $BinaryPath -Destination (Join-Path $BundleDir "maac-studio.exe")
    Copy-Item -Path (Join-Path $RepoRoot "studio\assets\maac-studio.ico") -Destination (Join-Path $BundleDir "maac-studio.ico")
    Copy-Item -Path (Join-Path $RepoRoot "README.md") -Destination $BundleDir
    Copy-Item -Path (Join-Path $RepoRoot "studio\README.md") -Destination (Join-Path $BundleDir "STUDIO_README.md")
    Copy-Item -Path (Join-Path $RepoRoot "LICENSE") -Destination $BundleDir
    Copy-Item -Path (Join-Path $RepoRoot "NOTICE") -Destination $BundleDir
    Copy-Item -Path (Join-Path $RepoRoot "CHANGELOG.md") -Destination $BundleDir
    Copy-Item -Path (Join-Path $RepoRoot "examples") -Destination (Join-Path $BundleDir "examples") -Recurse
    Copy-Item -Path (Join-Path $RepoRoot "schemas") -Destination (Join-Path $BundleDir "schemas") -Recurse

    $ArchivePath = Join-Path $OutDirAbs "$ArchiveStem.zip"
    if (Test-Path $ArchivePath) {
        Remove-Item -Force $ArchivePath
    }
    Compress-Archive -Path $BundleDir -DestinationPath $ArchivePath

    $Hash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $ShaPath = "$ArchivePath.sha256"
    "$Hash  $ArchiveStem.zip" | Set-Content -Path $ShaPath -NoNewline -Encoding Ascii

    Write-Host "Packaged $ArchivePath"
    Get-Content $ShaPath
}
finally {
    if (Test-Path $StageRoot) {
        Remove-Item -Recurse -Force $StageRoot
    }
}
