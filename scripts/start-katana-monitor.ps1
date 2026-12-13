<#
.SYNOPSIS
  Opens a VISIBLE terminal running the katana gateway plus the tabbed live
  dashboard (`katana monitor`).

.DESCRIPTION
  Single-keypress tab switching needs a real console, so this hosts the CLI in
  its own PowerShell window rather than redirecting its stdio (redirected stdio
  degrades the dashboard to Ctrl+C-only). The child is launched via
  -EncodedCommand so paths containing spaces survive intact.

  Inside that window:
    1..5            Overview / Routes / Models / Config / Help
    Up Down PgUp PgDn  scroll the route stream
    l               start local Qwen (strata serve) and register it for
                    swarm + architect + reviewer (persisted for next run)
    v               open the KATANA Studio desktop window
    q or Ctrl+C     stop the gateway

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\start-katana-monitor.ps1
  powershell -ExecutionPolicy Bypass -File scripts\start-katana-monitor.ps1 -Port 8787 -LaunchStrata
#>
[CmdletBinding()]
param(
    [int]$Port = 8787,
    [string]$LocalModel,
    [string]$CloudModel,
    [switch]$LaunchStrata
)

$ErrorActionPreference = 'Stop'

# Prefer the installed copy, fall back to the build outputs.
$candidates = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\katana\bin\katana.exe'),
    'D:\experiments\orchestrator\src-tauri\target\release\katana.exe',
    'D:\experiments\orchestrator\src-tauri\target\debug\katana.exe'
)
$exe = $null
foreach ($c in $candidates) {
    if (-not $exe -and (Test-Path -LiteralPath $c)) { $exe = $c }
}
if (-not $exe) { throw 'katana.exe not found - build it (cargo build --release).' }

$args = "--port $Port"
if ($PSBoundParameters.ContainsKey('LocalModel')) { $args += " --local-model '$LocalModel'" }
if ($PSBoundParameters.ContainsKey('CloudModel')) { $args += " --cloud-model '$CloudModel'" }
if ($LaunchStrata) { $args += ' --launch-strata' }

$inner = "& '$exe' monitor $args"
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))

Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoExit', '-EncodedCommand', $encoded) | Out-Null

Write-Host "launched: $exe monitor $args"
Write-Host "gateway : http://127.0.0.1:$Port/v1"
Write-Host 'tabs    : 1-5 switch   Up/Down/PgUp/PgDn scroll   l local engine   v Studio   q quits'
