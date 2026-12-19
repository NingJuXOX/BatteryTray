# Embedded in the executable. User paths arrive as data, never as commands.
function Install-BatteryTrayUpdate {
    param([scriptblock]$StopTray, [scriptblock]$StartTray, [int]$Attempts = 60)
    $ErrorActionPreference = 'Stop'
    $target = $env:BT_TARGET
    $next = $target + '.' + [Guid]::NewGuid().ToString('N') + '.new'
    $backup = $next + '.bak'
    $restart = $false
    $swapped = $false
    try {
        # Prepare on the destination volume before interrupting the tray.
        [IO.File]::Copy($env:BT_STAGED, $next)
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            $file = [IO.File]::OpenRead($next)
            if ($file.Length -ne [long]$env:BT_SIZE -or
                [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '') -ne $env:BT_HASH) {
                throw 'The copied installer failed verification.'
            }
        } finally {
            if ($file) { $file.Dispose() }
            $sha.Dispose()
        }
        & $StopTray
        $restart = $true
        for ($i = 1; $i -le $Attempts; $i++) {
            try {
                [IO.File]::Replace($next, $target, $backup)
                $swapped = $true
                break
            } catch {
                if ($i -eq $Attempts -or [IO.File]::Exists($backup)) { throw }
                Start-Sleep -Seconds 1
            }
        }
        & $StartTray
    } catch {
        $failure = $_
        if ($swapped) {
            [IO.File]::Replace($backup, $target, $next)
        } elseif (![IO.File]::Exists($target) -and [IO.File]::Exists($backup)) {
            [IO.File]::Move($backup, $target)
        }
        if ($restart) { & $StartTray }
        throw $failure
    } finally {
        Remove-Item -LiteralPath $next -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $backup, $env:BT_STAGED -Force -ErrorAction SilentlyContinue
}

function Start-BatteryTrayUpdate {
    try {
        Install-BatteryTrayUpdate -StopTray {
            Get-CimInstance Win32_Process |
                Where-Object { $_.ExecutablePath -eq $env:BT_TARGET -and $_.ProcessId -ne [int]$env:BT_PID } |
                ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
        } -StartTray {
            $process = Start-Process -FilePath $env:BT_TARGET -WindowStyle Hidden -PassThru
            try {
                if ($process.WaitForExit(3000)) { throw 'Tray exited during startup.' }
            } finally { $process.Dispose() }
        }
    } catch {
        $log = Join-Path $env:APPDATA 'BatteryTray\update.log'
        Add-Content -LiteralPath $log -Value "[$(Get-Date)] $env:BT_TARGET - $_"
        exit 1
    }
}
