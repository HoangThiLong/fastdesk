$ErrorActionPreference = "Stop"

$nasmUserDir = Join-Path $env:LOCALAPPDATA "bin\NASM"
if ((-not (Get-Command nasm -ErrorAction SilentlyContinue)) -and (Test-Path $nasmUserDir)) {
    $env:Path = "$nasmUserDir;$env:Path"
}

Write-Host "[FastDesk] Checking formatting..." -ForegroundColor Cyan
cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[FastDesk] Running clippy..." -ForegroundColor Cyan
cargo clippy --workspace --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[FastDesk] Running workspace tests..." -ForegroundColor Cyan
cargo test --workspace
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
    Write-Host "[FastDesk] Checking dependency licenses..." -ForegroundColor Cyan
    cargo deny check licenses
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} else {
    Write-Host "[FastDesk] cargo-deny not installed; skipping license audit." -ForegroundColor Yellow
}

Write-Host "[FastDesk] All checks passed." -ForegroundColor Green
