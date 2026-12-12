# Petribox: runs hidden at every logon of `tester`.
#
# While the image is built, the first start after the install measures the
# idle desktop, reports it to the host and shuts down for sealing. Every
# other start runs the guest agent.
$ErrorActionPreference = 'Stop'
$home_dir = 'C:\ProgramData\Petribox'
$pending = "$home_dir\seal-pending"

# Build-time notes go to the first serial port, which the host keeps in
# the build log.
function Say([string]$line) {
    try {
        $port = New-Object System.IO.Ports.SerialPort 'COM1', 115200
        $port.Open()
        $port.WriteLine($line)
        $port.Close()
    } catch {}
}

if (Test-Path $pending) {
    try {
        Say 'PETRI-SETTLE start'
        Start-Sleep -Seconds 45
        # The agent opens the virtio port; .NET cannot open a device path.
        $agent = Start-Process 'C:\Program Files\Petribox\petribox-agent.exe' `
            -ArgumentList '--report-idle' -Wait -PassThru -WindowStyle Hidden
        if ($agent.ExitCode -ne 0) { throw "the agent could not report ($($agent.ExitCode))" }
        Say 'PETRI-SETTLE reported'
        Remove-Item $pending -Force
    } catch {
        Say "PETRI-SETTLE-FAIL $($_.Exception.Message)"
    }
    Stop-Computer -Force
    exit 0
}

& 'C:\Program Files\Petribox\petribox-agent.exe'
exit $LASTEXITCODE
