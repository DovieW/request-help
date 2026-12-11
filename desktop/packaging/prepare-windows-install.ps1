$ErrorActionPreference = 'Stop'
$directory = $env:REQUEST_HELP_INSTALL_DIR
$appPath = Join-Path $directory 'request-help.exe'
$watcherPath = Join-Path $directory 'request-watch.exe'

function Find-InstalledProcess($name, $path) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path }
}

$restartWatcher = $false
try {
    foreach ($watcher in (Find-InstalledProcess 'request-watch' $watcherPath)) {
        $restartWatcher = $true
        $watcher | Stop-Process
        if (!$watcher.WaitForExit(5000)) { throw 'Notification helper is still running.' }
    }

    foreach ($app in (Find-InstalledProcess 'request-help' $appPath)) {
        if ($app.HasExited) { continue }
        if (!$app.CloseMainWindow()) {
            if ($app.HasExited) { continue }
            throw 'Request Help could not close its window.'
        }
        if (!$app.WaitForExit(10000)) { throw 'Request Help is still running.' }
    }
} catch {
    if ($restartWatcher -and !(Find-InstalledProcess 'request-watch' $watcherPath)) {
        Start-Process -FilePath $watcherPath -ArgumentList ('--watch "' + $appPath + '"')
    }
    exit 1
}

if ($restartWatcher) { exit 2 }
exit 0
