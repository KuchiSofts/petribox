# Petribox: runs hidden at every logon of `tester`, with the account's full
# rights, and keeps the guest agent running.
#
# Task Scheduler restarts a task only when it fails to launch, not when
# the program exits. The agent exits when its port is not there yet early
# in the logon, or when the link breaks, so this loop starts it again.
# Each exit is noted on the first serial port, which the host keeps in
# the sandbox's serial.log.

function Say([string]$line) {
    try {
        $port = New-Object System.IO.Ports.SerialPort 'COM1', 115200
        $port.Open()
        $port.WriteLine($line)
        $port.Close()
    } catch {}
}

$agent = 'C:\Program Files\Petribox\petribox-agent.exe'
while ($true) {
    $said = & $agent 2>&1 | Out-String
    Say "PETRI-AGENT exit $LASTEXITCODE $($said.Trim())"
    Start-Sleep -Seconds 5
}
