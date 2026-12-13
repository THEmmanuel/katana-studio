# verify-katana.ps1
# KATANA Studio deterministic E2E verification.
#
#  1. Runs the offline mock-upstream suite: cargo test --test e2e_katana
#  2. If STRATA_LIVE=1 OR an OPENROUTER_API_KEY is present (env or .env), performs a
#     real round-trip through a running `katana start local monitor` gateway.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\verify-katana.ps1
#   $env:STRATA_LIVE=1; powershell -ExecutionPolicy Bypass -File scripts\verify-katana.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\verify-katana.ps1 -Port 8787 -Model auto

[CmdletBinding()]
param(
    [int]$Port = 8787,
    [string]$Model = "auto",
    [string]$CloudModel = $(if ($env:KATANA_CLOUD_MODEL) { $env:KATANA_CLOUD_MODEL } else { "google/gemini-2.5-flash" })
)

$ErrorActionPreference = 'Continue'

$repoRoot = Split-Path -Parent $PSScriptRoot
$srcTauri = Join-Path $repoRoot 'src-tauri'
$endpoint = "http://127.0.0.1:$Port/v1"

function Get-DotEnvValue {
    param([string]$Path, [string]$Key)
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $pattern = "^\s*" + [regex]::Escape($Key) + "\s*=\s*(.*)\s*$"
    foreach ($line in Get-Content -LiteralPath $Path) {
        if ($line -match $pattern) {
            return $Matches[1].Trim().Trim('"').Trim("'")
        }
    }
    return $null
}

Write-Host "== KATANA E2E :: offline mock suite ==" -ForegroundColor Cyan
Write-Host "   workspace: $srcTauri"

Push-Location $srcTauri
try {
    & cargo test --test e2e_katana 2>&1 | ForEach-Object { Write-Host $_ }
    $code = $LASTEXITCODE
    if ($code -ne 0) {
        Write-Host "Offline E2E suite FAILED (exit $code)." -ForegroundColor Red
        exit $code
    }
} finally {
    Pop-Location
}

Write-Host "Offline E2E suite PASSED." -ForegroundColor Green

# ---------------------------------------------------------------------------
# Optional live round-trip
# ---------------------------------------------------------------------------

$liveRequested = ($env:STRATA_LIVE -eq '1')
$key = $env:OPENROUTER_API_KEY
if ([string]::IsNullOrWhiteSpace($key)) {
    foreach ($envFile in @(
        (Join-Path $repoRoot '.env'),
        (Join-Path $srcTauri '.env'),
        (Join-Path (Split-Path -Parent $repoRoot) '.env')
    )) {
        $candidate = Get-DotEnvValue -Path $envFile -Key 'OPENROUTER_API_KEY'
        if (-not [string]::IsNullOrWhiteSpace($candidate)) {
            $key = $candidate
            break
        }
    }
}

if (-not $liveRequested -and [string]::IsNullOrWhiteSpace($key)) {
    Write-Host "Live round-trip skipped (set STRATA_LIVE=1 or OPENROUTER_API_KEY to enable)." -ForegroundColor Yellow
    exit 0
}

Write-Host "== KATANA E2E :: live round-trip ==" -ForegroundColor Cyan
Write-Host "   endpoint : $endpoint"
Write-Host "   model    : $Model (cloud=$CloudModel)"

try {
    $health = Invoke-RestMethod -Method Get -Uri "$endpoint/health" -TimeoutSec 5
    Write-Host ("   health   : " + ($health | ConvertTo-Json -Compress))
} catch {
    Write-Host "Gateway is not reachable at $endpoint." -ForegroundColor Red
    Write-Host "Launch it first: katana start local monitor --port $Port --cloud-model $CloudModel" -ForegroundColor Yellow
    exit 1
}

$payload = @{
    model = $Model
    messages = @(@{ role = 'user'; content = 'Reply with exactly LIVE-OK' })
    max_tokens = 24
    stream = $false
} | ConvertTo-Json -Depth 6

$sw = [System.Diagnostics.Stopwatch]::StartNew()
try {
    $response = Invoke-RestMethod -Method Post -Uri "$endpoint/chat/completions" `
        -ContentType 'application/json' -Body $payload -TimeoutSec 180
} catch {
    Write-Host "Live completion request failed: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
$sw.Stop()

$content = ''
try { $content = [string]$response.choices[0].message.content } catch { }
Write-Host ("   elapsed  : {0:N0} ms" -f $sw.Elapsed.TotalMilliseconds)
Write-Host "   reply    : $content"

if ($content.Trim() -ne 'LIVE-OK') {
    Write-Host "Live smoke FAILED: expected exactly 'LIVE-OK'." -ForegroundColor Red
    exit 1
}

Write-Host "Live round-trip PASSED." -ForegroundColor Green
exit 0
