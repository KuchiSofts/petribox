# Petribox: runs once, at the first logon of `tester`, while the image is
# built. It installs the virtio drivers and the guest agent, applies the trim
# and shuts the machine down. Every line it reports goes to the first serial
# port, which the host keeps in the build log.
#
# The trim uses documented policies only. Defender's real-time protection
# stays on.
param([Parameter(Mandatory = $true)][string]$Stick)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$home_dir = 'C:\ProgramData\Petribox'
$install = 'C:\Program Files\Petribox'
New-Item -ItemType Directory -Force $home_dir, $install | Out-Null

function Say([string]$line) {
    Add-Content -Path "$home_dir\build.log" -Value $line
    try {
        $port = New-Object System.IO.Ports.SerialPort 'COM1', 115200
        $port.Open()
        $port.WriteLine($line)
        $port.Close()
    } catch {}
}

function Set-Policy([string]$key, [string]$name, [int]$value) {
    $path = "HKLM:\SOFTWARE\Policies\Microsoft\$key"
    New-Item -Path $path -Force | Out-Null
    New-ItemProperty -Path $path -Name $name -Value $value -PropertyType DWord -Force | Out-Null
}

try {
    Say 'PETRI-STEP drivers'
    $virtio = Get-Volume | Where-Object { $_.FileSystemLabel -like 'virtio-win*' } | Select-Object -First 1
    if (-not $virtio) { throw 'the virtio-win CD is not in the machine' }
    foreach ($driver in 'vioserial', 'Balloon', 'NetKVM', 'viogpudo', 'vioinput') {
        $dir = "$($virtio.DriveLetter):\$driver\w11\amd64"
        if (-not (Test-Path $dir)) { throw "the virtio-win CD has no $driver driver for Windows 11" }
        & pnputil.exe /add-driver "$dir\*.inf" /install | Out-Null
        # 0 is done, 3010 is done and wants a restart, 259 is nothing to do.
        if ($LASTEXITCODE -notin 0, 3010, 259) { throw "pnputil could not install $driver ($LASTEXITCODE)" }
    }

    Say 'PETRI-STEP agent'
    Copy-Item "$Stick\petribox-agent.exe" "$install\petribox-agent.exe" -Force
    Copy-Item "$Stick\start.ps1" "$home_dir\start.ps1" -Force
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' `
        -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$home_dir\start.ps1`""
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User 'tester'
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
    # The virtio serial port opens only with tester's full administrator
    # token. Programs the host runs in the guest therefore run elevated,
    # which also spares installers a UAC prompt nobody could answer.
    $principal = New-ScheduledTaskPrincipal -UserId 'tester' -LogonType Interactive -RunLevel Highest
    Register-ScheduledTask -TaskName 'Petribox agent' -Action $action -Trigger $trigger `
        -Settings $settings -Principal $principal -Force | Out-Null

    # Every sandbox logs in as tester by itself. The account has no password.
    $winlogon = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
    Set-ItemProperty $winlogon -Name AutoAdminLogon -Value '1'
    Set-ItemProperty $winlogon -Name DefaultUserName -Value 'tester'
    Set-ItemProperty $winlogon -Name DefaultPassword -Value ''
    Remove-ItemProperty $winlogon -Name AutoLogonCount -ErrorAction SilentlyContinue

    Say 'PETRI-STEP trim'
    Set-Policy 'Windows\DataCollection' 'AllowTelemetry' 0
    Set-Policy 'Windows\CloudContent' 'DisableWindowsConsumerFeatures' 1
    Set-Policy 'Windows\CloudContent' 'DisableSoftLanding' 1
    Set-Policy 'Windows\Windows Search' 'AllowCortana' 0
    Set-Policy 'Windows\Windows Search' 'DisableWebSearch' 1
    Set-Policy 'Windows\Windows Search' 'ConnectedSearchUseWeb' 0
    Set-Policy 'Windows\OneDrive' 'DisableFileSyncNGSC' 1
    Set-Policy 'Dsh' 'AllowNewsAndInterests' 0
    Set-Policy 'Windows\WindowsUpdate' 'DoNotConnectToWindowsUpdateInternetLocations' 1
    Set-Policy 'Windows\WindowsUpdate\AU' 'NoAutoUpdate' 1
    Set-Policy 'Windows\DeliveryOptimization' 'DODownloadMode' 99
    Set-Policy 'Windows Defender\Spynet' 'SubmitSamplesConsent' 2
    Set-Policy 'Windows\OOBE' 'DisablePrivacyExperience' 1
    foreach ($service in 'wuauserv', 'WSearch') {
        Stop-Service $service -Force -ErrorAction SilentlyContinue
        Set-Service $service -StartupType Disabled
    }
    $keep = 'Microsoft.WindowsStore', 'Microsoft.WindowsCalculator', 'Microsoft.WindowsNotepad',
        'Microsoft.Paint', 'Microsoft.Windows.Photos', 'Microsoft.WindowsTerminal',
        'Microsoft.DesktopAppInstaller', 'Microsoft.StorePurchaseApp', 'Microsoft.SecHealthUI',
        'Microsoft.VCLibs', 'Microsoft.UI.Xaml', 'Microsoft.NET.Native', 'Microsoft.WindowsAppRuntime'
    foreach ($package in Get-AppxProvisionedPackage -Online) {
        $wanted = $keep | Where-Object { $package.DisplayName -like "$_*" }
        if (-not $wanted) {
            Remove-AppxProvisionedPackage -Online -PackageName $package.PackageName -ErrorAction SilentlyContinue | Out-Null
        }
    }

    # Freed blocks go back to the host, so the sealed image is smaller. It
    # only saves space, so a volume that refuses it does not stop the build.
    try {
        Optimize-Volume -DriveLetter C -ReTrim -ErrorAction Stop | Out-Null
    } catch {
        Say "PETRI-NOTE retrim skipped: $($_.Exception.Message)"
    }

    # The next start measures the idle desktop, then shuts down for sealing.
    # start.ps1 removes the mark when it is done.
    New-Item -ItemType File -Force "$home_dir\seal-pending" | Out-Null
    & icacls.exe "$home_dir\seal-pending" /grant 'tester:M' | Out-Null
    Say 'PETRI-BUILD-OK'
} catch {
    Say "PETRI-BUILD-FAIL $($_.Exception.Message)"
}
& shutdown.exe /s /t 5 /f
