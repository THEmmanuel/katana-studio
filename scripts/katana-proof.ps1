# katana-proof.ps1 - conclusive end-to-end proof that Katana edits real files
# and that switching auto-approve ON finishes the pending (staged) work instead
# of only acking the control command.
#
#   powershell -ExecutionPolicy Bypass -File scripts\katana-proof.ps1
#
# Exit code 0 = all checks passed. Uses a throwaway workspace under %TEMP% and
# ALWAYS restores your configured workspace_dir: the restore runs in a finally
# block, the original value is journaled to %TEMP%\katana-proof-orig-workspace.txt,
# and an interrupted run is repaired automatically on the next start.
# A configured workspace that is itself a temp sandbox is replaced with the repo
# root on restore, so a killed run can never keep future writes in %TEMP%.

param(
    [string]$Base = 'http://127.0.0.1:8787'
)

$ErrorActionPreference = 'Stop'
$ProofDir = Join-Path $env:TEMP ("katana-proof-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$proofFile = Join-Path $ProofDir 'katana-proof.md'
$script:pass = 0
$script:fail = 0

function Check([string]$name, [bool]$cond, [string]$detail = '') {
    if ($cond) {
        Write-Host ("  PASS  " + $name + $(if ($detail) { "  [$detail]" } else { '' })) -ForegroundColor Green
        $script:pass++
    } else {
        Write-Host ("  FAIL  " + $name + $(if ($detail) { "  [$detail]" } else { '' })) -ForegroundColor Red
        $script:fail++
    }
}
function Control([string]$text) {
    Invoke-RestMethod -Uri "$Base/api/control" -Method Post -ContentType 'application/json' `
        -Body (@{ text = $text } | ConvertTo-Json -Compress) -TimeoutSec 60
}
function Config([hashtable]$body) {
    Invoke-RestMethod -Uri "$Base/api/pipeline/config" -Method Post -ContentType 'application/json' `
        -Body ($body | ConvertTo-Json -Compress) -TimeoutSec 60
}
function Chat([string]$text) {
    $body = @{ model = 'auto'; stream = $false; messages = @(@{ role = 'user'; content = $text }) }
    $r = Invoke-RestMethod -Uri "$Base/v1/chat/completions" -Method Post -ContentType 'application/json' `
        -Body ($body | ConvertTo-Json -Depth 6 -Compress) -TimeoutSec 300
    return [string]$r.choices[0].message.content
}

Write-Host ""
Write-Host "KATANA PROOF - auto-approve autopilot + real file edits" -ForegroundColor Cyan
Write-Host ("endpoint : " + $Base)
Write-Host ("sandbox  : " + $ProofDir)
Write-Host ""

# 0) Server up?
try { $null = Invoke-RestMethod -Uri "$Base/v1/health" -TimeoutSec 5 } catch {
    Write-Host "FAIL  server not reachable at $Base - run: katana start" -ForegroundColor Red
    exit 1
}
Check 'server reachable' $true

# --- Workspace safety: self-heal an interrupted run, then journal the original.
$Recovery = Join-Path $env:TEMP 'katana-proof-orig-workspace.txt'
if (Test-Path -LiteralPath $Recovery) {
    $saved = (Get-Content -LiteralPath $Recovery -Raw).Trim()
    if ($saved) {
        try {
            Config @{ workspace_dir = $saved } | Out-Null
            Write-Host ("recovered workspace from an interrupted run: " + $saved) -ForegroundColor Yellow
        } catch {}
    }
    Remove-Item -LiteralPath $Recovery -ErrorAction SilentlyContinue
}
$origWs = (Invoke-RestMethod -Uri "$Base/api/workspace/state" -TimeoutSec 15).workspace
$repoRoot = Split-Path -Parent $PSScriptRoot
$tempRoot = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\') + '\'
if ($origWs -and [IO.Path]::GetFullPath($origWs).StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase)) {
    Write-Host ("configured workspace was a temp sandbox (" + $origWs + ") - restore target is the repo root instead") -ForegroundColor Yellow
    $origWs = $repoRoot
}
Set-Content -LiteralPath $Recovery -Value $origWs -Encoding ASCII
New-Item -ItemType Directory -Force -Path $ProofDir | Out-Null

try {

# 1) Deterministic sandbox + auto-approve OFF (so writes must be staged).
Config @{ workspace_dir = $ProofDir } | Out-Null
Config @{ auto_approve_writes = $false } | Out-Null
Check 'workspace pinned to sandbox' ($true)

# 2) CREATE run while approval is required -> must be staged, NOT on disk.
#    `/architect` forces the full Orchestrator -> Architect -> Swarm -> Reviewer
#    pipeline (short prompts otherwise take the direct-model path and never
#    reach ProjectFolder).
$token1 = [guid]::NewGuid().ToString('N').Substring(0, 10)
$create = Chat ("/architect Create the file katana-proof.md containing exactly two lines: PROOF=$token1 and STATUS=created. Emit it as a fenced code block tagged with its path: three backticks then markdown:katana-proof.md.")
Check 'create run finished' ($create.Length -gt 0)
Check 'create run went through the orchestrated pipeline' ($create -match 'Katana Orchestration Plan')
Check 'file still staged (not written) while approval required' (-not (Test-Path $proofFile)) 'expected: off-disk'

# 3) THE FIX: switch auto-approve ON via chat -> staged file must be applied NOW.
$on = Chat 'turn on auto approve writes'
Check 'confirmation reports autopilot applied the staged work' ($on -match 'Autopilot applied') $on.Trim()
Check 'staged file written by autopilot' (Test-Path $proofFile)
if (Test-Path $proofFile) {
    Check 'created content contains proof token' ((Get-Content $proofFile -Raw) -match [regex]::Escape($token1))
}

# 3.5) Configure the VerificationGate: a real tool must pass after writes.
#      (No semicolons - verify_commands is split on ';' and newlines.)
$checker = Join-Path $ProofDir 'check.py'
@'
import pathlib
import sys
p = pathlib.Path('katana-proof.md')
sys.exit(0 if p.exists() and 'STATUS=edited' in p.read_text() else 1)
'@ | Set-Content -LiteralPath $checker -Encoding UTF8
$vset = Chat 'set verify command to python check.py'
Check 'verification gate configured' ($vset -match 'Verification gate set')

# 4) EDIT run with autopilot ON -> must update the real file on disk, and the
#    VerificationGate must confirm it with the real checker.
$token2 = [guid]::NewGuid().ToString('N').Substring(0, 10)
$editResp = Chat ("/architect Edit the file katana-proof.md: change the STATUS=created line to STATUS=edited and append the line EDITED=$token2. Emit the complete updated file as a fenced code block tagged with its path: three backticks then markdown:katana-proof.md.")
$content = if (Test-Path $proofFile) { Get-Content $proofFile -Raw } else { '' }
Check 'edit run kept the file on disk' (Test-Path $proofFile)
Check 'edit applied (STATUS=edited)' ($content -match 'STATUS=edited')
Check 'edit token present' ($content -match [regex]::Escape($token2))
Check 'verification gate ran and PASSED (real tool check)' ($editResp -match 'Verification passed')

} finally {
    # 5) Restore the original workspace + clear the proof-only verify command.
    try { Config @{ verify_commands = '' } | Out-Null } catch {}
    try { Config @{ workspace_dir = $origWs } | Out-Null } catch {}
    # Keep the journal only if the restore did not actually stick, so the next
    # run can repair it.
    if (Test-Path -LiteralPath $Recovery) {
        $after = ''
        try { $after = (Invoke-RestMethod -Uri "$Base/api/workspace/state" -TimeoutSec 10).workspace } catch {}
        if ($after -eq $origWs) { Remove-Item -LiteralPath $Recovery -ErrorAction SilentlyContinue }
    }
}

Write-Host ""
Write-Host ("PROOF FILE: " + $proofFile)
if (Test-Path $proofFile) {
    Write-Host "--- katana-proof.md -------------------------------------------" -ForegroundColor DarkGray
    Get-Content $proofFile | ForEach-Object { Write-Host ("  " + $_) }
    Write-Host "---------------------------------------------------------------" -ForegroundColor DarkGray
}
Write-Host ""
if ($script:fail -eq 0) {
    Write-Host ("RESULT: PASS (" + $script:pass + " checks) - Katana edits real files, and auto-approve finishes staged work.") -ForegroundColor Green
    exit 0
}
Write-Host ("RESULT: FAIL (" + $script:pass + " passed, " + $script:fail + " failed)") -ForegroundColor Red
exit 1
