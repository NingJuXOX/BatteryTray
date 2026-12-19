#requires -Version 7.0
# Run after cargo build --release. Each trial gets its own temporary APPDATA.
[CmdletBinding()]
param(
    [string]$Program = (Join-Path $PSScriptRoot '..\target\release\battery-tray.exe'),
    [ValidateRange(1,32)][int[]]$Counts = @(1,5,10,20,32),
    [ValidateSet('builtin','custom')][string[]]$Icons = @('builtin','custom'),
    [ValidateRange(1,10)][int]$Repeat = 1,
    [switch]$Idle,
    [switch]$Long
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Program).Path
$root = (Resolve-Path -LiteralPath "$PSScriptRoot\..").Path
$temp = [IO.Directory]::CreateDirectory((Join-Path $root 'target\tmp')).FullName
$run = Join-Path $temp ('panel-' + [Guid]::NewGuid().ToString('N'))
$profile = [IO.Directory]::CreateDirectory("$run\BatteryTray").FullName
try {
    foreach ($repeatIndex in 1..$Repeat) {
        foreach ($icon in $Icons) {
            foreach ($count in $Counts) {
                $devices = @(foreach ($i in 1..$count) {
                    $item = @{key="demo-$i";name="Demo $i";uid=$i;icon='mouse';show_in_tray=$false}
                    if ($icon -eq 'custom') {
                        $item.icon = 'custom'
                        $item.icon_path = "$profile\demo-$i.png"
                        Copy-Item -LiteralPath "$root\assets\app-source-256.png" -Destination $item.icon_path -Force
                    }
                    $item
                })
                $now = [DateTimeOffset]::Now
                $readings = @(foreach ($item in $devices) {
                    @{key=$item.key;name=$item.name;percent=(10 + $item.uid * 7 % 90);status='ok'
                      source='fixture';message='';detail=@{};updated=$now.ToString('o')}
                })
                @{devices=$devices;interval=60} | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 "$profile\config.json"
                @{readings=$readings;sequence=1;published_ms=$now.ToUnixTimeMilliseconds()} |
                    ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 "$profile\readings.json"
                $report = "$run\trial-$repeatIndex-$icon-$count.txt"
                $start = [Diagnostics.ProcessStartInfo]::new($exe, '--anim-probe')
                if ($Idle) { $start.Arguments += ' --probe-idle' }
                if ($Long) { $start.Arguments += ' --probe-long' }
                $start.UseShellExecute = $false
                $start.Environment['APPDATA'] = $run
                $start.Environment['BATTERYTRAY_PROBE_REPORT'] = $report
                $start.RedirectStandardOutput = $true
                $start.RedirectStandardError = $true
                $p = [Diagnostics.Process]::Start($start)
                try {
                    $stdout = $p.StandardOutput.ReadToEndAsync()
                    $stderr = $p.StandardError.ReadToEndAsync()
                    $clock = [Diagnostics.Stopwatch]::StartNew()
                    $peak = 0
                    $limit = if ($Long) { 185 } else { 45 }
                    $samples = @()
                    $idleSamples = @()
                    while (!$p.WaitForExit(200)) {
                        if ($clock.Elapsed.TotalSeconds -gt $limit) { $p.Kill(); $p.WaitForExit(); throw 'Probe timed out' }
                        $p.Refresh()
                        if ($p.HasExited) { break }
                        $peak = [Math]::Max([long]$peak, $p.WorkingSet64)
                        $t = $clock.Elapsed.TotalSeconds
                        $sample = @{t=$t;cpu=$p.TotalProcessorTime.TotalSeconds;mem=$p.WorkingSet64;handles=$p.HandleCount}
                        if ($Idle -and $t -ge 2 -and $t -lt 9) { $idleSamples += $sample }
                        if (!$Idle -or $t -gt 10.5) { $samples += $sample }
                    }
                    $status = $p.ExitCode
                    if (!(Test-Path -LiteralPath $report)) { throw "No report (exit $status) $($stderr.Result)" }
                    $lines = Get-Content -LiteralPath $report
                    $row = [ordered]@{trial=$repeatIndex;icons=$icon;devices=$count;exitCode=$status
                        passed=@($lines -match '^round=.*result=pass').Count
                        sampledPeakMiB=[Math]::Round($peak / 1MB,1)}
                    $segments = if ($Long) { 192 } else { 24 }
                    $expected = if ($icon -eq 'custom') { $count } else { 0 }
                    $fixture = $lines -match "^devices=$count custom=$expected readings=$count idle_frames=(\d+)$"
                    if ($fixture.Count -ne 1 -or $fixture[0] -notmatch 'idle_frames=(\d+)$') {
                        throw "Probe did not load expected fixture ($count $icon). $($lines -match '^devices=')"
                    }
                    $row.idleFrames = [int]$Matches[1]
                    if ($Idle) {
                        if ($idleSamples.Count -lt 2 -or !$row.idleFrames) { throw 'Missing idle samples' }
                        $a, $b = $idleSamples[0], $idleSamples[-1]
                        $row.idleSeconds = [Math]::Round($b.t - $a.t, 2)
                        $row.idleCpuPctOneCore = [Math]::Round(100 * ($b.cpu - $a.cpu) / ($b.t - $a.t), 3)
                        $row.idleMiB = [Math]::Round($b.mem / 1MB, 1)
                        $row.idleHandles = $b.handles
                    }
                    if ($samples.Count -ge 10) {
                        $row.activeStartHandles = $samples[4].handles
                        $row.activeEndHandles = $samples[-3].handles
                        $row.activeStartMiB = [Math]::Round($samples[4].mem / 1MB, 1)
                        $row.activeEndMiB = [Math]::Round($samples[-3].mem / 1MB, 1)
                    }
                    foreach ($line in $lines) {
                        if ($line -match '^budget_us=\d+ intervals=(\d+) over_budget=(\d+)') {
                            $row.intervals = [int]$Matches[1]
                            $row.over10ms = [int]$Matches[2]
                        } elseif ($line -match '^timing=(\w+) count=\d+ p50_us=(\d+) p95_us=(\d+) max_us=(\d+)') {
                            $row["$($Matches[1])_p50_us"] = [int]$Matches[2]
                            $row["$($Matches[1])_p95_us"] = [int]$Matches[3]
                            $row["$($Matches[1])_max_us"] = [int]$Matches[4]
                        }
                    }
                    if ($status -notin 0,1 -or !$row.intervals -or !$row.prepare_p95_us -or
                        @($lines -match '^round=').Count -ne $segments -or ($lines -match '^FAIL timeout')) {
                        throw "Incomplete probe (exit $status) $($stderr.Result)"
                    }
                    [pscustomobject]$row
                } finally {
                    if (!$p.HasExited) { $p.Kill(); $p.WaitForExit() }
                    $p.Dispose()
                }
            }
        }
    }
} finally {
    $resolved = (Resolve-Path -LiteralPath $run).Path
    if ((Split-Path $resolved) -eq $temp -and (Split-Path $resolved -Leaf) -match '^panel-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
