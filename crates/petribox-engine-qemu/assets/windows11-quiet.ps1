# Petribox: keeps a new sandbox quiet after it starts. The first sign-in
# runs this once as SYSTEM, after Windows setup, which turns the update
# service back on: only SYSTEM may turn off the Windows Update services and
# tasks below, which otherwise busied every sandbox for about a minute, two
# minutes after it started.
#
# Nothing here is required: a failure is written to quiet-notes.txt, which
# the first sign-in reports, and the build goes on.

$home_dir = 'C:\ProgramData\Petribox'
New-Item -ItemType Directory -Force $home_dir | Out-Null
$notes = "$home_dir\quiet-notes.txt"

function Note([string]$line) {
    Add-Content -Path $notes -Value $line
}

# The orchestrator that starts update scans and the medic that turns it back
# on. A sandbox ends with its window: an update would be lost. The update
# service itself (wuauserv) is left alone: Windows starts it on demand again
# whatever its setting.
foreach ($service in 'UsoSvc', 'WaaSMedicSvc') {
    try {
        Set-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\$service" -Name Start -Value 4 -ErrorAction Stop
    } catch {
        Note "${service} stays on: $($_.Exception.Message)"
    }
}

foreach ($path in '\Microsoft\Windows\UpdateOrchestrator\', '\Microsoft\Windows\WindowsUpdate\', '\Microsoft\Windows\WaaSMedic\') {
    foreach ($task in Get-ScheduledTask -TaskPath $path -ErrorAction SilentlyContinue) {
        try {
            $task | Disable-ScheduledTask -ErrorAction Stop | Out-Null
        } catch {
            # Some tasks remove themselves once they have run.
            if (Get-ScheduledTask -TaskPath $path -TaskName $task.TaskName -ErrorAction SilentlyContinue) {
                Note "task $($task.TaskName) stays on: $($_.Exception.Message)"
            }
        }
    }
}

# The first sign-in waits for this.
Set-Content -Path "$home_dir\quiet.done" -Value 'done'
