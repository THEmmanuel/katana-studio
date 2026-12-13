# install-katana-path.ps1
#
# Makes the built `katana` CLI resolvable from any terminal (fixes
# "The term 'katana' is not recognized as the name of a cmdlet ...").
#
#   pwsh -File .\scripts\install-katana-path.ps1            # install / refresh
#   pwsh -File .\scripts\install-katana-path.ps1 -Uninstall  # remove from PATH
#
# It copies the newest built binary into %LOCALAPPDATA%\Programs\katana\bin and
# appends that folder to the *User* PATH (idempotent, no admin required).

[CmdletBinding()]
param([switch]$Uninstall)

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\katana\bin'

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ([string]::IsNullOrWhiteSpace($userPath)) { $userPath = '' }
$entries = @($userPath -split ';' | Where-Object { $_ -ne '' })

function Test-SamePath([string]$a, [string]$b) {
    try { return [IO.Path]::GetFullPath($a).TrimEnd('\') -ieq [IO.Path]::GetFullPath($b).TrimEnd('\') }
    catch { return $false }
}

if ($Uninstall) {
    $kept = $entries | Where-Object { -not (Test-SamePath $_ $installDir) }
    Set-Item -Path Env:Path -Value ($kept -join ';')
    [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
    Write-Host "Removed $installDir from User PATH."
    return
}

$built = @(
    (Join-Path $repo 'src-tauri\target\release\katana.exe'),
    (Join-Path $repo 'src-tauri\target\debug\katana.exe')
) | Where-Object { Test-Path -LiteralPath $_ } |
    ForEach-Object { Get-Item -LiteralPath $_ } |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1

if (-not $built) {
    throw @"
No katana.exe found. Build it first:

  cd '$repo\ui'; npm install; npm run build
  cd '$repo\src-tauri'; cargo build --release
"@
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item -LiteralPath $built.FullName -Destination (Join-Path $installDir 'katana.exe') -Force

# The bin links the rlib statically, but ship the cdylib too in case a future
# build switches to dynamic linking.
$dll = Join-Path $built.DirectoryName 'katana_lib.dll'
if (Test-Path -LiteralPath $dll) { Copy-Item -LiteralPath $dll -Destination $installDir -Force }

if (-not ($entries | Where-Object { Test-SamePath $_ $installDir })) {
    [Environment]::SetEnvironmentVariable('Path', (($entries + $installDir) -join ';'), 'User')
    Write-Host "Added $installDir to User PATH."
} else {
    Write-Host "$installDir is already on User PATH."
}
# The credential must be discoverable outside the repo: cli::load_dotenv also
# reads %LOCALAPPDATA%\katana\.env, so seed it once from the project .env.
# (No key is ever echoed; the file keeps whatever permissions it inherits.)
$userEnvDir = Join-Path $env:LOCALAPPDATA 'katana'
$userEnv = Join-Path $userEnvDir '.env'
# The project .env may live at the repo root or one level up (the workspace root).
$repoEnvCandidates = @(
    (Join-Path $repo '.env'),
    (Join-Path (Split-Path -Parent $repo) '.env'),
    (Join-Path (Get-Location).Path '.env')
)
$repoEnv = $repoEnvCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if ($repoEnv -and -not (Test-Path -LiteralPath $userEnv)) {
    New-Item -ItemType Directory -Force -Path $userEnvDir | Out-Null
    Copy-Item -LiteralPath $repoEnv -Destination $userEnv -Force
    Write-Host "Copied $repoEnv to $userEnv (credential now reachable from any directory)."
} elseif (Test-Path -LiteralPath $userEnv) {
    Write-Host "Credential file already present: $userEnv"
} else {
    Write-Host "No project .env found (looked in: $($repoEnvCandidates -join ', ')) - cloud models will stay unauthenticated."
}

Write-Host "Installed: $(Join-Path $installDir 'katana.exe')"
Write-Host "Open a NEW terminal, then run: katana --help"