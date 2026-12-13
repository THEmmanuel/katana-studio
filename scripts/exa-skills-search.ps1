$line = (Get-Content D:\experiments\.env) | Where-Object { $_ -match '^EXA_API_KEY=' }
if (-not $line) { Write-Output 'NO EXA KEY'; exit 1 }
$key = $line.Substring('EXA_API_KEY='.Length).Trim().Trim('"').Trim("'")
$queries = @(
    'best MCP servers for coding agents serena ast-grep context7 playwright desktop commander',
    'LLM agent skill markdown telegraphic handoff context compression best practices'
)
foreach ($q in $queries) {
    Write-Output "=== QUERY: $q"
    $body = @{ query = $q; numResults = 5; type = 'auto' } | ConvertTo-Json
    try {
        $resp = Invoke-RestMethod -Uri 'https://api.exa.ai/search' -Method Post -Headers @{ 'x-api-key' = $key; 'Content-Type' = 'application/json' } -Body $body -TimeoutSec 30
        foreach ($r in $resp.results) {
            Write-Output (" - " + $r.title + " | " + $r.url)
            if ($r.snippet) { Write-Output ("   " + $r.snippet.Substring(0, [Math]::Min(220, $r.snippet.Length))) }
        }
    } catch {
        Write-Output (' EXA ERR: ' + $_.Exception.Message)
    }
}