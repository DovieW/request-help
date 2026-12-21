$ErrorActionPreference = 'Stop'
$directory = $env:REQUEST_HELP_INSTALL_DIR
$appPath = Join-Path $directory 'request-help.exe'
$watcherPath = Join-Path $directory 'request-watch.exe'

function Find-InstalledProcess($name, $path) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path }
}

$restartWatcher = $false
$failureCode = 4
try {
    foreach ($watcher in (Find-InstalledProcess 'request-watch' $watcherPath)) {
        $restartWatcher = $true
        $watcher | Stop-Process
        if (!$watcher.WaitForExit(5000)) { throw 'Notification helper is still running.' }
    }

    $failureCode = 3
    foreach ($app in (Find-InstalledProcess 'request-help' $appPath)) {
        $deadline = [System.Diagnostics.Stopwatch]::StartNew()
        $lastWindow = [IntPtr]::Zero
        while (!$app.HasExited -and $deadline.ElapsedMilliseconds -lt 10000) {
            $app.Refresh()
            if ($app.HasExited) { break }
            # Windows may report a secondary window, such as Diagnostics, first.
            $window = $app.MainWindowHandle
            if ($window -ne [IntPtr]::Zero -and $window -ne $lastWindow) {
                if ($app.CloseMainWindow()) { $lastWindow = $window }
            }
            if ($app.WaitForExit(250)) { break }
        }
        if (!$app.HasExited) { throw 'Request Help is still running.' }
    }
} catch {
    if ($restartWatcher -and !(Find-InstalledProcess 'request-watch' $watcherPath)) {
        Start-Process -FilePath $watcherPath -ArgumentList ('--watch "' + $appPath + '"')
    }
    exit $failureCode
}

if ($restartWatcher) { exit 2 }
exit 0
