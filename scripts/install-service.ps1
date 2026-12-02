param(
    [string]$BinaryPath = ""
)

$ErrorActionPreference = "Stop"
$ServiceName = "FastDeskService"

$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    Write-Error "Vui long mo PowerShell voi quyen Administrator (Run as Administrator) de cai dat $ServiceName."
    exit 1
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($BinaryPath)) {
    $candidates = @(
        (Join-Path $repoRoot "target\release\fastdesk-host.exe"),
        (Join-Path $PSScriptRoot "fastdesk-host.exe"),
        (Join-Path (Get-Location) "fastdesk-host.exe")
    )
    $BinaryPath = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if ([string]::IsNullOrWhiteSpace($BinaryPath) -or -not (Test-Path $BinaryPath)) {
    Write-Error "Khong tim thay fastdesk-host.exe. Hay chay ./scripts/build-windows.ps1 -Release hoac truyen -BinaryPath."
    exit 1
}

$resolvedExe = (Resolve-Path $BinaryPath).Path
Write-Host "[FastDesk] Su dung binary: $resolvedExe"

$existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($null -ne $existing) {
    Write-Host "[FastDesk] Dang dung va go $ServiceName cu..."
    if ($existing.Status -ne "Stopped") {
        & sc.exe stop $ServiceName | Out-Null
        for ($i = 0; $i -lt 20; $i++) {
            Start-Sleep -Milliseconds 300
            $st = (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue).Status
            if ($st -eq "Stopped") { break }
        }
    }
    & sc.exe delete $ServiceName | Out-Null
    Start-Sleep -Milliseconds 500
}

$binArg = "`"$resolvedExe`" --service"
Write-Host "[FastDesk] Dang tao Windows Service $ServiceName (LocalSystem)..."
& sc.exe create $ServiceName "binPath=" $binArg "start=" auto "DisplayName=" "FastDesk Elevated Input Service"
if ($LASTEXITCODE -ne 0) {
    Write-Error "sc.exe create that bai (exit code $LASTEXITCODE)."
    exit $LASTEXITCODE
}

& sc.exe description $ServiceName "Ho tro SendInput quyen SYSTEM de dieu khien cua so Administrator/Task Manager cho FastDesk Host." | Out-Null

Write-Host "[FastDesk] Dang khoi dong $ServiceName..."
& sc.exe start $ServiceName
if ($LASTEXITCODE -ne 0) {
    Write-Error "sc.exe start that bai (exit code $LASTEXITCODE)."
    exit $LASTEXITCODE
}

Start-Sleep -Seconds 1
$svc = Get-Service -Name $ServiceName
Write-Host "[FastDesk] Trang thai $ServiceName`: $($svc.Status)"
