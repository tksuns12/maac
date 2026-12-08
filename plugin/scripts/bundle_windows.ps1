param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Target,
    [Parameter(Mandatory = $true)][string]$BundledDir,
    [Parameter(Mandatory = $true)][string]$OutDir
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$archiveName = "maac-plugins-v$Version-$Target"
$stageDir = Join-Path $OutDir $archiveName

if (Test-Path $stageDir) {
    Remove-Item -Recurse -Force $stageDir
}
New-Item -ItemType Directory -Force -Path (Join-Path $stageDir "CLAP") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $stageDir "VST3") | Out-Null

foreach ($name in @("MaaC Arranger.clap", "MaaC Listen.clap")) {
    $src = Join-Path $BundledDir $name
    if (-not (Test-Path $src)) { throw "Missing CLAP bundle: $src" }
    Copy-Item -Recurse -Force $src (Join-Path $stageDir "CLAP\$name")
}

foreach ($name in @("MaaC Arranger.vst3", "MaaC Listen.vst3")) {
    $src = Join-Path $BundledDir $name
    if (-not (Test-Path $src)) { throw "Missing VST3 bundle: $src" }
    Copy-Item -Recurse -Force $src (Join-Path $stageDir "VST3\$name")
}

$installer = @'
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$clapDest = Join-Path $env:LOCALAPPDATA "Programs\Common\CLAP"
$vst3Dest = Join-Path $env:LOCALAPPDATA "Programs\Common\VST3"
New-Item -ItemType Directory -Force -Path $clapDest | Out-Null
New-Item -ItemType Directory -Force -Path $vst3Dest | Out-Null

foreach ($item in Get-ChildItem (Join-Path $here "CLAP\*.clap")) {
    $target = Join-Path $clapDest $item.Name
    if (Test-Path $target) { Remove-Item -Recurse -Force $target }
    Copy-Item -Recurse -Force $item.FullName $target
    Write-Host "Installed: $target"
}
foreach ($item in Get-ChildItem (Join-Path $here "VST3\*.vst3")) {
    $target = Join-Path $vst3Dest $item.Name
    if (Test-Path $target) { Remove-Item -Recurse -Force $target }
    Copy-Item -Recurse -Force $item.FullName $target
    Write-Host "Installed: $target"
}
Write-Host ""
Write-Host "MaaC Arranger and MaaC Listen installed. Restart your DAW to rescan CLAP/VST3 plugins."
'@
Set-Content -Path (Join-Path $stageDir "install-windows.ps1") -Value $installer -Encoding UTF8

$docSrc = Join-Path $repoRoot "docs\plugins.md"
if (-not (Test-Path $docSrc)) { $docSrc = Join-Path $repoRoot "README.md" }
Copy-Item $docSrc (Join-Path $stageDir "README.md")
Copy-Item (Join-Path $repoRoot "LICENSE"), (Join-Path $repoRoot "NOTICE"), (Join-Path $repoRoot "CHANGELOG.md") $stageDir

$zipPath = Join-Path $OutDir "$archiveName.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path $stageDir -DestinationPath $zipPath
$hash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  $archiveName.zip" | Set-Content -Path "$zipPath.sha256" -NoNewline -Encoding Ascii
Write-Host "Bundled $zipPath"
