# hyperwave installer for Windows
# Usage:
#   irm https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/jmelosegui/hyperwave/main/scripts/install.ps1))) -Prerelease
#
# Environment:
#   HYPERWAVE_INSTALL_DIR   where to put hyperwave.exe (default: %LOCALAPPDATA%\Programs\hyperwave)
#   HYPERWAVE_VERSION_TAG   install this release tag instead of the latest (for example v0.2.0)
#   HYPERWAVE_DOWNLOAD_BASE download from this base URL instead of GitHub releases (for mirrors)

[CmdletBinding()]
param(
    [switch]$Prerelease
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$Repo = "jmelosegui/hyperwave"
$InstallDir = if ($env:HYPERWAVE_INSTALL_DIR) { $env:HYPERWAVE_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\hyperwave" }
$DownloadBase = if ($env:HYPERWAVE_DOWNLOAD_BASE) { $env:HYPERWAVE_DOWNLOAD_BASE.TrimEnd('/') } else { "https://github.com/$Repo/releases/download" }

function Write-Info { param($msg) Write-Host "==> " -ForegroundColor Green -NoNewline; Write-Host $msg }
function Write-Warn { param($msg) Write-Host "warning: " -ForegroundColor Yellow -NoNewline; Write-Host $msg }
function Write-Err  { param($msg) Write-Host "error: " -ForegroundColor Red -NoNewline; Write-Host $msg; exit 1 }

if ($Prerelease) {
    Write-Info "Installing hyperwave (including pre-releases)..."
} else {
    Write-Info "Installing hyperwave..."
}

# Detect architecture (PROCESSOR_ARCHITEW6432 is set for 32-bit shells on 64-bit Windows)
$CpuArch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
$Arch = switch -Wildcard ($CpuArch) {
    "AMD64" { "amd64" }
    "ARM64" { "arm64" }
    default { Write-Err "unsupported architecture: $CpuArch" }
}
Write-Info "Detected: windows-$Arch"

# Resolve release tag
$Headers = @{ "User-Agent" = "hyperwave-installer" }
if ($env:HYPERWAVE_VERSION_TAG) {
    $Tag = $env:HYPERWAVE_VERSION_TAG
} else {
    try {
        if ($Prerelease) {
            $Releases = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases?per_page=1" -Headers $Headers
            if (-not $Releases -or $Releases.Count -eq 0) {
                Write-Err "no releases found. See https://github.com/$Repo/releases"
            }
            $Tag = $Releases[0].tag_name
        } else {
            $Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $Headers
            $Tag = $Release.tag_name
        }
    } catch {
        Write-Err "could not determine release tag. See https://github.com/$Repo/releases"
    }
}

if (-not $Tag) {
    Write-Err "could not determine release tag. See https://github.com/$Repo/releases"
}

Write-Info "Release: $Tag"

# Archive name: hyperwave_<version-without-v>_windows_<arch>.zip
$Version = if ($Tag.StartsWith("v")) { $Tag.Substring(1) } else { $Tag }
$Filename = "hyperwave_${Version}_windows_${Arch}.zip"
$Url = "$DownloadBase/$Tag/$Filename"

$TempBase = (Get-Item $env:TEMP).FullName
$TempDir = Join-Path $TempBase "hyperwave-install-$PID"
$ZipPath = Join-Path $TempDir $Filename
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

$Target = Join-Path $InstallDir "hyperwave.exe"
$Restart = $false

try {
    Write-Info "Downloading $Url..."
    Invoke-WebRequest -Uri $Url -OutFile $ZipPath -UseBasicParsing -Headers $Headers

    # Checksum verification
    $ChecksumsUrl = "$DownloadBase/$Tag/checksums.txt"
    $ChecksumsPath = Join-Path $TempDir "checksums.txt"
    $HaveChecksums = $true
    try {
        Invoke-WebRequest -Uri $ChecksumsUrl -OutFile $ChecksumsPath -UseBasicParsing -Headers $Headers -ErrorAction Stop
    } catch {
        $HaveChecksums = $false
    }
    if ($HaveChecksums) {
        Write-Info "Verifying checksum..."
        $expectedLine = (Get-Content $ChecksumsPath | Where-Object { $_ -match "\s\*?$([regex]::Escape($Filename))\s*$" } | Select-Object -First 1)
        if ($expectedLine) {
            $expected = ($expectedLine -split '\s+')[0]
            $actual = (Get-FileHash $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($expected.ToLowerInvariant() -ne $actual) {
                Write-Err "checksum mismatch for $Filename"
            }
        } else {
            Write-Warn "no checksum entry for $Filename; skipping verification"
        }
    }

    Write-Info "Extracting..."
    Expand-Archive -Path $ZipPath -DestinationPath $TempDir -Force

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    # Remember whether a daemon is running so the new version can take over afterwards.
    if (Test-Path $Target) {
        & $Target service status *> $null
        if ($LASTEXITCODE -eq 0) { $Restart = $true }
    }

    # A running hyperwave.exe (an agent's stdio proxy, or `hyperwave update` itself) cannot be
    # overwritten, but it can be renamed. Move it aside, then put the new one in place.
    $Old = Join-Path $InstallDir "hyperwave.exe.old"
    if (Test-Path $Old) { Remove-Item -Force $Old -ErrorAction SilentlyContinue }
    if (Test-Path $Target) {
        if (Test-Path $Old) {
            $Old = Join-Path $InstallDir ("hyperwave.exe.old-" + [DateTime]::Now.ToString("yyyyMMddHHmmss"))
        }
        Move-Item -Force -Path $Target -Destination $Old
    }

    Write-Info "Installing to $InstallDir..."
    Copy-Item -Path (Join-Path $TempDir "hyperwave.exe") -Destination $Target -Force
    Unblock-File -Path $Target
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Recurse -Force $TempDir -ErrorAction SilentlyContinue
    }
}

# Add to user PATH if missing
$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not $UserPath) { $UserPath = "" }
$pathSegments = $UserPath -split ';' | Where-Object { $_ -ne "" }
if ($pathSegments -notcontains $InstallDir) {
    Write-Info "Adding $InstallDir to user PATH..."
    $newPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    $env:Path = "$env:Path;$InstallDir"
    Write-Info "Restart your shell to pick up the updated PATH."
}

Write-Info "Successfully installed hyperwave!"
& $Target --version

if ($Restart) {
    Write-Info "Restarting the hyperwave daemon..."
    & $Target service stop *> $null
    & $Target service start
    if ($LASTEXITCODE -ne 0) { Write-Warn "could not restart the daemon; run: hyperwave service start" }
}

# Remove binaries moved aside by earlier updates (one still in use stays until the next update).
Get-ChildItem -Path $InstallDir -Filter "hyperwave.exe.old*" -ErrorAction SilentlyContinue |
    Remove-Item -Force -ErrorAction SilentlyContinue

Write-Host ""
Write-Info "Next: run 'hyperwave setup' to connect Telegram and your agents."
