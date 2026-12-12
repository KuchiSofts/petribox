# Petribox: runs hidden at every logon of `tester`.
#
# While the image is built, the first start after the install measures the
# idle desktop, reports it to the host and shuts down for sealing. Every
# other start runs the guest agent.
$ErrorActionPreference = 'Stop'
$home_dir = 'C:\ProgramData\Petribox'
$pending = "$home_dir\seal-pending"

if (Test-Path $pending) {
    Start-Sleep -Seconds 45
    $os = Get-CimInstance Win32_OperatingSystem
    $used = $os.TotalVisibleMemorySize - $os.FreePhysicalMemory
    $port = [System.IO.File]::Open('\\.\Global\petribox.agent', 'Open', 'ReadWrite')
    $line = [System.Text.Encoding]::ASCII.GetBytes("IDLE used_kb=$used`n")
    $port.Write($line, 0, $line.Length)
    $port.Flush()
    $port.Close()
    Remove-Item $pending -Force
    Stop-Computer -Force
    exit 0
}

& 'C:\Program Files\Petribox\petribox-agent.exe'
exit $LASTEXITCODE
