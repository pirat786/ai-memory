param(
    [switch]$FromSource
)

$ErrorActionPreference = "Stop"
$Repo = "pirat786/ai-memory"
$BinDir = Join-Path $env:LOCALAPPDATA "ai-memory\bin"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$Target = Join-Path $BinDir "aimem.exe"

if ($FromSource) {
    Write-Host "Building aimem-cli from source (no GUI/Tauri dependencies)..."
    cargo build --release -p aimem-cli
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item "target\release\aimem.exe" $Target -Force
} else {
    $Url = "https://github.com/$Repo/releases/latest/download/aimem-windows-x64.exe"
    Write-Host "Downloading $Url -> $Target ..."
    Invoke-WebRequest -Uri $Url -OutFile $Target
}

& $Target setup
