# run-visible.ps1
# Launches a shell command in a NEW visible terminal window so the user can watch it run.
# Streams the command's output (all streams) to a temp log, waits for the window to finish,
# then prints the captured output back to the caller (so the agent still receives results).
#
# Usage:
#   & scripts/run-visible.ps1 -Command "cargo check" -Workdir "D:\experiments\orchestrator\src-tauri"
#   & scripts/run-visible.ps1 "npm install"            # positional command, current dir

param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Command,

    [Parameter(Position = 1)]
    [string]$Workdir = (Get-Location).Path
)

$ErrorActionPreference = 'Continue'

# Unique log file per invocation. Pre-create it so the read-back never fails even if the
# child window produces no output or exits early.
$log = Join-Path $env:TEMP ("orch-vis-" + [guid]::NewGuid().ToString('N').Substring(0, 10) + ".log")
Set-Content -LiteralPath $log -Value '' -Encoding UTF8

# Build the inner script. $Command is embedded verbatim (variable expansion is single-pass,
# so any $vars / quotes inside it are preserved). Wrap it in a scriptblock and merge ALL
# streams (*>&1) into Tee-Object so nothing is lost and no mid-pipeline 2>&1 parse issues.
$inner = @"
Set-Location -LiteralPath '$Workdir'
Write-Host ('[KATANA] ' + (Get-Location)) -ForegroundColor Cyan
try {
    & { $Command } *>&1 | Tee-Object -FilePath '$log'
} catch {
    (`$_.Exception.Message | Out-String) | Tee-Object -FilePath '$log' -Append
}
"@

# Launch a fresh, visible PowerShell window. -Wait blocks until the window's command exits.
$proc = Start-Process -FilePath "powershell.exe" `
    -ArgumentList @('-NoProfile', '-Command', $inner) `
    -PassThru -Wait

# Read back whatever the command produced.
$output = Get-Content -LiteralPath $log -Raw
Remove-Item -LiteralPath $log -ErrorAction SilentlyContinue

if ($null -ne $output -and $output.Trim().Length -gt 0) {
    Write-Output $output
}

if ($null -ne $proc -and $proc.ExitCode) { exit $proc.ExitCode } else { exit 0 }
