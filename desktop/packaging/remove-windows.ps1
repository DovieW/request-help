$ErrorActionPreference = 'Stop'
try {
    $app = Get-Process -Id ([int]$env:REQUEST_HELP_PID) -ErrorAction SilentlyContinue
    if ($app) { $app.WaitForExit() }

    foreach ($path in (ConvertFrom-Json $env:REQUEST_HELP_FILES)) {
        for ($attempt = 0; (Test-Path -LiteralPath $path); $attempt++) {
            try {
                Remove-Item -LiteralPath $path -Force
            } catch {
                if ($attempt -ge 20) { throw }
                Start-Sleep -Milliseconds 250
            }
        }
    }

    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\RequestHelp'
    if (Test-Path -LiteralPath $key) {
        Remove-Item -LiteralPath $key -Force
    }
    if ((Test-Path -LiteralPath $env:REQUEST_HELP_INSTALL_DIR -PathType Container) -and
        !(Get-ChildItem -LiteralPath $env:REQUEST_HELP_INSTALL_DIR -Force)) {
        [System.IO.Directory]::Delete($env:REQUEST_HELP_INSTALL_DIR)
    }
} catch {
    Add-Type -AssemblyName System.Windows.Forms
    [System.Windows.Forms.MessageBox]::Show($_.Exception.Message, 'Request Help uninstall incomplete')
    exit 1
}
