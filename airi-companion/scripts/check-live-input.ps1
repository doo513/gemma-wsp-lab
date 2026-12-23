# Read-only verification, scoped to the running app and the last watch-study session.
# Emits counters only. Does not read credentials or send media.
param([Parameter(Mandatory)][string]$VideoId)
$ErrorActionPreference = 'Stop'
$apps = @(Get-Process -Name airi-companion -ErrorAction SilentlyContinue)
if ($apps.Count -ne 1) { throw 'Expected a single running AIRI Companion process.' }
$app = $apps[0]
$start = ([DateTimeOffset]$app.StartTime).ToUnixTimeMilliseconds()
$path = Join-Path $env:LOCALAPPDATA 'com.local.airi-companion/logs/agent-metrics.jsonl'
$tcp = @(Get-NetTCPConnection -OwningProcess $app.Id -LocalPort 9935 -ErrorAction SilentlyContinue)
$connected = @($tcp | Where-Object State -eq 'Established').Count -gt 0
$key = "live-$VideoId"
$watch = @()
$frames = @()
$lastKey = ''
$resets = 0
$questions = @()
$other = 0
if (Test-Path -LiteralPath $path) {
    foreach ($line in (Get-Content -LiteralPath $path -Encoding UTF8)) {
        try { $row = $line | ConvertFrom-Json -ErrorAction Stop } catch { continue }
        if ($row.at -lt $start) { continue }
        if ($row.kind -eq 'watch_study') {
            $info = $row.data
            if ($info.stage -eq 'ready') { $lastKey = '' }
            if ($info.stage -eq 'watch') {
                $lastKey = $info.key
                if ($lastKey -eq $key) { $watch += $info }
            }
            if ($info.key -eq $key -and $info.stage -eq 'question') {
                $questions += $info | Select-Object minute,failed,tools,frames,firstMs
            }
            continue
        }
        if ($row.lane -ne 1 -or !$row.event) { continue }
        if ($lastKey -ne $key -or $row.input -ne 'live' -or !$row.frameIds.Count -or $null -eq $row.mediaPosMs) {
            $other++
            continue
        }
        if ($frames.Count -and $row.mediaPosMs -lt $frames[-1].mediaPosMs) { $resets++ }
        $frames += $row
    }
}
$ids = @($frames | ForEach-Object { $_.frameIds } | Sort-Object -Unique)
$observed = $frames.Count -gt 1 -and $ids.Count -gt 1 -and $frames[-1].mediaPosMs -gt $frames[0].mediaPosMs
$age = if ($frames.Count) { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $frames[-1].at }
[pscustomobject]@{
    version = $app.FileVersion
    listening = @($tcp | Where-Object State -eq 'Listen').Count -gt 0
    connected = $connected
    studyMatches = $lastKey -eq $key
    watchedMs = if ($watch.Count) { $watch[-1].elapsedMs } else { 0 }
    playerPositionMs = if ($watch.Count) { $watch[-1].positionMs }
    receivedAtLastHeartbeat = if ($watch.Count) { $watch[-1].frames }
    liveObservations = $frames.Count
    otherObservations = $other
    distinctFrameIds = $ids.Count
    backwardsSteps = $resets
    lastResultAgeMs = $age
    recentLiveInput = $observed -and $connected -and $lastKey -eq $key -and $age -lt 30000 -and $resets -eq 0
    latest = @($frames | Select-Object -Last 6 frameIds,mediaPosMs,elapsedMs,ocrChars)
    questions = $questions
} | ConvertTo-Json -Depth 5
