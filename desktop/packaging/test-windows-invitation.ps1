# Exercise a real Windows PE overlay in an isolated build runner. Never press Start.
param([Parameter(Mandatory=$true)][string]$Client)
$ErrorActionPreference = 'Stop'
$fixture = Join-Path ([IO.Path]::GetTempPath()) ("Request-Help-" + [guid]::NewGuid().ToString('N') + '.exe')
$ticket = [Text.Encoding]::ASCII.GetBytes(('x' * 43))
$marker = [Text.Encoding]::ASCII.GetBytes("REQUEST-HELP-INVITE:1" + [char]10)
$source = [IO.File]::ReadAllBytes((Resolve-Path $Client).Path)
$stream = [IO.MemoryStream]::new()
$sha = [Security.Cryptography.SHA256]::Create()
$process = $null
try {
    $stream.Write($source, 0, $source.Length)
    $stream.Write($ticket, 0, $ticket.Length)
    $digest = $sha.ComputeHash($stream.ToArray())
    $stream.Write($digest, 0, $digest.Length)
    $stream.Write($marker, 0, $marker.Length)
    [IO.File]::WriteAllBytes($fixture, $stream.ToArray())
    $process = Start-Process -FilePath $fixture -PassThru
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        $process.Refresh()
        if ($process.HasExited -or $process.MainWindowTitle -eq 'One-time help from Dovie') { break }
        Start-Sleep -Milliseconds 250
    }
    if ($process.HasExited -or $process.MainWindowTitle -ne 'One-time help from Dovie') {
        throw 'The personalized binary did not open the one-time consent prompt.'
    }
    if (!$process.CloseMainWindow() -or !$process.WaitForExit(10000) -or $process.ExitCode -ne 0) {
        throw 'Closing the invitation did not exit cleanly.'
    }
} finally {
    if ($process -and !$process.HasExited) { $process | Stop-Process }
    $sha.Dispose()
    $stream.Dispose()
    Remove-Item -LiteralPath $fixture -ErrorAction SilentlyContinue
}
