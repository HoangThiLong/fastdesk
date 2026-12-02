$ErrorActionPreference = "Stop"
$ServiceName = "FastDeskService"

$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    Write-Error "Vui long mo PowerShell voi quyen Administrator (Run as Administrator) de go $ServiceName."
    exit 1
}

$existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($null -eq $existing) {
    Write-Host "[FastDesk] Service $ServiceName chua duoc cai dat."
    exit 0
}

if ($existing.Status -ne "Stopped") {
    Write-Host "[FastDesk] Dang dung $ServiceName..."
    & sc.exe stop $ServiceName | Out-Null
    for ($i = 0; $i -lt 25; $i++) {
        Start-Sleep -Milliseconds 300
        $st = (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue).Status
        if ($st -eq "Stopped") { break }
    }
}

Write-Host "[FastDesk] Dang xoa $ServiceName..."
& sc.exe delete $ServiceName
if ($LASTEXITCODE -ne 0) {
    Write-Error "sc.exe delete that bai (exit code $LASTEXITCODE)."
    exit $LASTEXITCODE
}

Write-Host "[FastDesk] Da go bo $ServiceName thanh cong."
