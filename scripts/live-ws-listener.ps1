# Live WS listener: appends every /api/ws event (one JSON per line) to ws-events.log
$ErrorActionPreference = 'Stop'
$uri = 'ws://127.0.0.1:8787/api/ws'
$log = 'D:\experiments\orchestrator\ws-events.log'
$ws = New-Object System.Net.WebSockets.ClientWebSocket
$cts = New-Object System.Threading.CancellationTokenSource
$ws.ConnectAsync($uri, $cts.Token).Wait()
Add-Content -Path $log -Value '{"__listener":"connected"}'
$buf = New-Object 'byte[]' 262144
while (-not $cts.IsCancellationRequested) {
    try {
        $ms = New-Object System.IO.MemoryStream
        do {
            $seg = New-Object System.ArraySegment[byte] -ArgumentList @(,$buf)
            $res = $ws.ReceiveAsync($seg, $cts.Token).Result
            if ($res.MessageType -eq 'Close') { break }
            $ms.Write($buf, 0, $res.Count)
        } while (-not $res.EndOfMessage)
        if ($res.MessageType -eq 'Close') { break }
        $text = [System.Text.Encoding]::UTF8.GetString($ms.ToArray())
        Add-Content -Path $log -Value $text
    } catch { break }
}