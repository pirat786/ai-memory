param(
    [switch]$FromSource
)

$ErrorActionPreference = "Stop"
$Repo = if ($env:AIMEM_REPO) { $env:AIMEM_REPO } else { "pirat786/ai-memory" }
$Branch = if ($env:AIMEM_BRANCH) { $env:AIMEM_BRANCH } else { "main" }
$BinDir = if ($env:AIMEM_BIN_DIR) { $env:AIMEM_BIN_DIR } else { Join-Path $env:LOCALAPPDATA "ai-memory\bin" }
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$Target = Join-Path $BinDir "aimem.exe"

if (-not $FromSource -and $env:AIMEM_FROM_SOURCE -match "^(1|true|yes)$") {
    $FromSource = $true
}

function Install-BinarySafe {
    param(
        [Parameter(Mandatory = $true)][string]$SourcePath,
        [Parameter(Mandatory = $true)][string]$DestPath
    )
    $BackupPath = "$DestPath.old"
    if (Test-Path $BackupPath) {
        try { Remove-Item $BackupPath -Force -ErrorAction Stop } catch {}
    }
    if (Test-Path $DestPath) {
        try {
            Remove-Item $DestPath -Force -ErrorAction Stop
        } catch {
            # Running executable (e.g. active MCP server) cannot be overwritten on Windows, but can be renamed.
            $FallbackBackup = if (Test-Path $BackupPath) { "$DestPath.$([DateTimeOffset]::UtcNow.ToUnixTimeSeconds()).old" } else { $BackupPath }
            Move-Item -Path $DestPath -Destination $FallbackBackup -Force
        }
    }
    Copy-Item -Path $SourcePath -Destination $DestPath -Force
}

function Find-LocalRepoRoot {
    $Candidates = @()
    if ($PSScriptRoot) {
        $Candidates += (Join-Path $PSScriptRoot "..")
    }
    $Candidates += (Get-Location).Path
    foreach ($Dir in $Candidates) {
        if (-not $Dir) { continue }
        $CargoToml = Join-Path $Dir "Cargo.toml"
        $CliCargo = Join-Path $Dir "crates\aimem-cli\Cargo.toml"
        if ((Test-Path $CargoToml) -and (Test-Path $CliCargo)) {
            return (Resolve-Path $Dir).Path
        }
    }
    return $null
}

$TempDir = $null
try {
    if ($FromSource) {
        if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
            throw "Rust/Cargo is required for -FromSource. Install it from https://rustup.rs/ and re-run."
        }
        $RepoRoot = Find-LocalRepoRoot
        if (-not $RepoRoot) {
            if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
                throw "Git is required to clone $Repo automatically. Install Git or run inside the cloned repository."
            }
            $TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("ai-memory-install-" + [Guid]::NewGuid().ToString("N"))
            $RepoRoot = Join-Path $TempDir "repo"
            Write-Host "Cloning https://github.com/$Repo.git ($Branch) ..."
            git clone --depth 1 --branch $Branch "https://github.com/$Repo.git" $RepoRoot
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        }
        Write-Host "Building aimem-cli from source in $RepoRoot (no GUI/Tauri dependencies)..."
        Push-Location $RepoRoot
        try {
            cargo build --release -p aimem-cli
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            $BuiltExe = Join-Path $RepoRoot "target\release\aimem.exe"
            Install-BinarySafe -SourcePath $BuiltExe -DestPath $Target
        } finally {
            Pop-Location
        }
    } else {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $Url = "https://github.com/$Repo/releases/latest/download/aimem-windows-x64.exe"
        $TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("ai-memory-install-" + [Guid]::NewGuid().ToString("N"))
        New-Item -ItemType Directory -Force -Path $TempDir | Out-Null
        $TempExe = Join-Path $TempDir "aimem.exe"
        Write-Host "Downloading $Url ..."
        Invoke-WebRequest -Uri $Url -OutFile $TempExe -UseBasicParsing
        Install-BinarySafe -SourcePath $TempExe -DestPath $Target
    }

    Write-Host "Installed binary -> $Target"
    & $Target setup
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    if ($TempDir -and (Test-Path $TempDir)) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
