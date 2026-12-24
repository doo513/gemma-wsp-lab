param(
  [string]$Server,
  [string]$Model,
  [string]$Projector,
  [int]$Port=18091,
  [switch]$Build,
  [switch]$Evidence,
  [switch]$YouTube
)
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot -Parent
if ($Build) { & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'build-windows.ps1') -Benchmark; if ($LASTEXITCODE) {throw 'Test build failed'} }
$exe=Join-Path $env:LOCALAPPDATA 'AiriCompanionBuild/x86_64-pc-windows-msvc/release/airi-runtime-bench.exe'
if (!$Server) { $Server=Join-Path (Split-Path $root -Parent) 'screen-vision-benchmark/artifacts/runtime/cuda/llama-server.exe' }
if (!$Model) {
  $snapshots=Join-Path $HOME '.cache/huggingface/hub/models--unsloth--gemma-4-E4B-it-GGUF/snapshots'
  $Model=(Get-ChildItem -LiteralPath $snapshots -Filter 'gemma-4-E4B-it-Q4_K_M.gguf' -File -Recurse | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
}
if (!$Projector) { $Projector=Join-Path (Split-Path $Model -Parent) 'mmproj-BF16.gguf' }
foreach ($path in @($exe,$Server,$Model,$Projector)) {
  if (!$path -or !(Test-Path -LiteralPath $path -PathType Leaf)) {throw "Required file missing $path"}
}
$listeners=[Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()
if ($listeners.Port -contains 9935 -or $listeners.Port -contains $Port) {throw 'Test needs the app bridge and test model port free. No process was stopped.'}
$env:AIRI_BENCH_PROFILE=[guid]::NewGuid().ToString('N')
$dir=Join-Path $env:APPDATA "com.local.airi-companion.runtimebench/$env:AIRI_BENCH_PROFILE"
New-Item -ItemType Directory -Path $dir | Out-Null
Write-Output "Benchmark $dir"
@{
  baseUrl="http://127.0.0.1:$Port/v1"; serverExecutable=$Server; model=$Model; mmprojPath=$Projector
  voiceEnabled=$false; proactiveEnabled=$false; beatObserverEnabled=$true; videoChatterEnabled=$false
  asrFallbackMode='off'; auditReplayEnabled=(!$YouTube)
} | ConvertTo-Json | Set-Content -Encoding utf8 -LiteralPath (Join-Path $dir 'settings.json')
$results=Join-Path $dir 'results.jsonl'
$phases = if ($Evidence) { @('evidence') } elseif ($YouTube) { @('youtube','youtube_restore') } else { @('observe','restore') }
foreach ($phase in $phases) {
  $env:AIRI_BENCH_PHASE=$phase
  $p=Start-Process -FilePath $exe -WindowStyle Hidden -PassThru
  $deadline=(Get-Date).AddMinutes(6)
  $seen=0
  if (Test-Path -LiteralPath $results){$seen=@(Get-Content -LiteralPath $results).Count}
  do {
    $finished=$p.WaitForExit(1000)
    if (Test-Path -LiteralPath $results) {
      $rows=@(Get-Content -LiteralPath $results -Encoding utf8)
      while ($seen -lt $rows.Count) {
        try { $row=$rows[$seen] | ConvertFrom-Json -ErrorAction Stop }
        catch { if (!$finished -and $seen -eq $rows.Count-1) { break }; throw }
        Write-Output "$($row.kind) $($row.key) $($row.elapsedMs) $($row.tools -join ',') $($row.reply) $($row.error)"
        $seen++
      }
    }
    if (!$finished -and (Get-Date) -gt $deadline) {
      $p.Kill()
      throw "Own test process timed out during $phase"
    }
  } until ($finished)
  if ($p.ExitCode -or $row.kind -ne 'complete' -or $row.phase -ne $phase) {throw "Incomplete $phase / exit $($p.ExitCode). See $dir"}
  Start-Sleep -Seconds 2
}
Write-Output "Results $results"
