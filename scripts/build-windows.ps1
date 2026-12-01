param(
    [switch]$Release
)

$ErrorActionPreference = "Stop"

$nasmUserDir = Join-Path $env:LOCALAPPDATA "bin\NASM"
if ((-not (Get-Command nasm -ErrorAction SilentlyContinue)) -and (Test-Path $nasmUserDir)) {
    $env:Path = "$nasmUserDir;$env:Path"
}

$mode = if ($Release) { "release" } else { "debug" }
Write-Host "[FastDesk] Building workspace ($mode)..." -ForegroundColor Cyan

if ($Release) {
    cargo build --workspace --release
} else {
    cargo build --workspace
}

if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$targetDir = Join-Path $PSScriptRoot "..\target\$mode"
$hostPath = Join-Path $targetDir "fastdesk-host.exe"
$clientPath = Join-Path $targetDir "fastdesk-client.exe"

if (-not (Test-Path $hostPath) -or -not (Test-Path $clientPath)) {
    Write-Error "[FastDesk] Expected binaries missing in $targetDir"
    exit 1
}

$hostInfo = Get-Item $hostPath
$clientInfo = Get-Item $clientPath

Write-Host "[FastDesk] Build succeeded:" -ForegroundColor Green
Write-Host ("  Host:   {0} ({1:N2} MB)" -f $hostInfo.FullName, ($hostInfo.Length / 1MB))
Write-Host ("  Client: {0} ({1:N2} MB)" -f $clientInfo.FullName, ($clientInfo.Length / 1MB))
