#Requires -Version 5.1
<#
  Headless verification for the katana tabbed monitor dashboard.

  Runs `katana monitor` once per tab (selected with KATANA_MONITOR_TAB), renders
  to a file, and asserts that the page-unique header for that tab appeared.

  Sampling early yields false negatives: startup probes Strata and opens the
  gateway before the first frame is drawn, so we wait for the frame first.

  Usage:  powershell -File scripts\verify-tabs.ps1
          powershell -File scripts\verify-tabs.ps1 -Exe <path> -Port 18792 -WaitSeconds 15
#>
param(
    [string]$Exe,
    [int]$Port = 18792,
    [int]$WaitSeconds = 12
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not $Exe) {
    $Exe = @(
        (Join-Path $root 'src-tauri\target\debug\katana.exe'),
        (Join-Path $root 'src-tauri\target\release\katana.exe')
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Exe -or -not (Test-Path $Exe)) { throw 'katana.exe not found - build it first.' }

$stdin = Join-Path $root 'smoke-stdin.txt'
if (-not (Test-Path $stdin)) { Set-Content -Path $stdin -Value '' -NoNewline }

# The tab strip prints all five labels on every page, so the labels cannot
# identify a tab on their own; these are the page-unique headers instead.
$tabs = @(
    @{ N = 1; Label = 'OVERVIEW'; Header = $null;                 NotHeader = @('ROUTE STREAM', 'PER-MODEL BREAKDOWN', 'RUNTIME CONFIG') },
    @{ N = 2; Label = 'ROUTES';   Header = 'ROUTE STREAM';        NotHeader = @() },
    @{ N = 3; Label = 'MODELS';   Header = 'PER-MODEL BREAKDOWN'; NotHeader = @() },
    @{ N = 4; Label = 'CONFIG';   Header = 'RUNTIME CONFIG';      NotHeader = @() },
    @{ N = 5; Label = 'HELP';     Header = 'KEYS';                NotHeader = @() }
)

$failed = 0
foreach ($t in $tabs) {
    $port = $Port + ($t.N - 1)
    $out = Join-Path $root "smoke-tab$($t.N).txt"
    $err = Join-Path $root "smoke-tab$($t.N).err.txt"

    $env:KATANA_MONITOR_TAB = "$($t.N)"     # inherited by the child process
    $proc = Start-Process -FilePath $Exe `
        -ArgumentList 'monitor', '--port', "$port" `
        -RedirectStandardInput $stdin `
        -RedirectStandardOutput $out `
        -RedirectStandardError $err `
        -PassThru -WindowStyle Hidden
    try {
        $exited = $proc.WaitForExit($WaitSeconds * 1000)   # $true => died before drawing
        $text = ''
        if (Test-Path $out) { $text = [string](Get-Content -Path $out -Raw) }

        $ok = -not $exited
        if ($t.Header) {
            $ok = $ok -and ($text -like "*$($t.Header)*")
        } else {
            $ok = $ok -and ($text -like "*$($t.Label)*")
        }
        foreach ($bad in $t.NotHeader) {
            if ($text -like "*$bad*") { $ok = $false }
        }

        $verdict = if ($ok) { 'OK  ' } else { 'MISS' }
        '{0} TAB {1} {2,-8} len={3,-6} header={4}' -f $verdict, $t.N, $t.Label, $text.Length, $t.Header
        if (-not $ok) {
            $failed++
            if ($exited) { "       exited early (code $($proc.ExitCode)); see $err" }
        }
    } finally {
        if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
        $proc.WaitForExit(2000) | Out-Null
        Remove-Item Env:\KATANA_MONITOR_TAB -ErrorAction SilentlyContinue
    }
}

if ($failed -gt 0) { "FAILED: $failed tab(s) did not render"; exit 1 }
'ALL 5 TABS OK'
exit 0
