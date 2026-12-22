$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$Src = Join-Path $RootDir "hooks\cacheguard.rs"
$Out = Join-Path $RootDir "hooks\cacheguard.exe"

& rustc -D warnings -O -C strip=symbols $Src -o $Out
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$Size = (Get-Item $Out).Length
Write-Output "Built $Out ($Size bytes)"
