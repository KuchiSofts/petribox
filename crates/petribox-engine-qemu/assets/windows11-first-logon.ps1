# Petribox: runs once, at the first logon of `tester`, while the image is
# built. It installs the virtio drivers and the guest agent, applies the trim
# and shuts the machine down. Every line it reports goes to the first serial
# port, which the host keeps in the build log.
#
# The trim uses documented policies, services and scheduled tasks only.
# Defender's real-time protection stays on at every level. -Trim super takes
# out more than the standard trim.
param(
    [Parameter(Mandatory = $true)][string]$Stick,
    [ValidateSet('standard', 'super')][string]$Trim = 'standard'
)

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
    # Creating a key that exists with -Force deletes its values.
    if (-not (Test-Path $path)) { New-Item -Path $path -Force | Out-Null }
    New-ItemProperty -Path $path -Name $name -Value $value -PropertyType DWord -Force | Out-Null
}

try {
    Say 'PETRI-STEP drivers'
    $virtio = Get-Volume | Where-Object { $_.FileSystemLabel -like 'virtio-win*' } | Select-Object -First 1
    if (-not $virtio) { throw 'the virtio-win CD is not in the machine' }
    # Windows 11 is build 22000 and later; the CD has a folder for each.
    $version = if ([Environment]::OSVersion.Version.Build -ge 22000) { 'w11' } else { 'w10' }
    foreach ($driver in 'vioserial', 'Balloon', 'NetKVM', 'viogpudo', 'vioinput') {
        $dir = "$($virtio.DriveLetter):\$driver\$version\amd64"
        if (-not (Test-Path $dir)) { throw "the virtio-win CD has no $driver driver for $version" }
        & pnputil.exe /add-driver "$dir\*.inf" /install | Out-Null
        # 0 is done, 3010 is done and wants a restart, 259 is nothing to do.
        if ($LASTEXITCODE -notin 0, 3010, 259) { throw "pnputil could not install $driver ($LASTEXITCODE)" }
    }

    Say 'PETRI-STEP agent'
    Copy-Item "$Stick\petribox-agent.exe" "$install\petribox-agent.exe" -Force
    Copy-Item "$Stick\start.ps1" "$install\start.ps1" -Force
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' `
        -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$install\start.ps1`""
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

    # Setup keeps a copy of the answer file. A product key in it is masked,
    # but nothing in it is needed any more.
    Remove-Item 'C:\Windows\Panther\unattend*.xml', 'C:\Windows\Panther\Unattend\*.xml' `
        -Force -ErrorAction SilentlyContinue

    # Windows keeps the installed product key in the registry, where any
    # program could read it. This clears that copy; activation still works.
    & cscript.exe //nologo "$env:SystemRoot\System32\slmgr.vbs" /cpky | Out-Null
    if ($LASTEXITCODE -ne 0) { Say "PETRI-NOTE slmgr /cpky ended with $LASTEXITCODE" }
    # slmgr leaves a plain-text copy for setup's own use. Windows does not
    # need it once installed and does not write it again.
    $spp = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\SoftwareProtectionPlatform'
    Remove-ItemProperty $spp BackupProductKeyDefault -ErrorAction SilentlyContinue

    # VLC Redesign, when the host put its installer on the stick (the host
    # checked it against the version pinned in Petribox). It plays the media
    # under test. It is optional: a failure is reported and the build goes on.
    if (Test-Path "$Stick\vlc-setup.exe") {
        Say 'PETRI-STEP apps'
        try {
            # No daily update check and no online subtitles: a sandbox sends
            # nothing on its own. Waiting with Start-Process would also wait for any
            # program setup starts (the player itself), so only setup is
            # waited for, for at most 10 minutes.
            $log = "$home_dir\vlc-setup.log"
            $vlc = Start-Process -FilePath "$Stick\vlc-setup.exe" -PassThru -ArgumentList `
                '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS', '/NOUPDATECHECK', '/NOONLINESUBS', `
                "/LOG=`"$log`""
            # Read now: PowerShell gives no exit code for a process whose
            # handle it never opened.
            $null = $vlc.Handle
            $finished = $vlc.WaitForExit(600000)
            # Nothing setup opened may run on into the image.
            Get-Process -Name 'vlc*' -ErrorAction SilentlyContinue | Stop-Process -Force
            if (-not $finished) {
                Stop-Process -Id $vlc.Id -Force -ErrorAction SilentlyContinue
                $last = Get-Content $log -Tail 1 -ErrorAction SilentlyContinue
                Say "PETRI-NOTE VLC Redesign setup took over 10 minutes and was stopped: $last"
            } elseif ($vlc.ExitCode -ne 0) {
                Say "PETRI-NOTE VLC Redesign setup ended with $($vlc.ExitCode)"
            } else {
                # Windows lets a program take file types only through the
                # user's own choice or this policy, read at every logon.
                $types = '.mp4', '.mkv', '.avi', '.mov', '.wmv', '.webm', '.flv', '.m4v', '.mpg', '.mpeg',
                    '.ts', '.m2ts', '.3gp', '.ogv', '.mp3', '.m4a', '.aac', '.flac', '.wav', '.ogg', '.opus',
                    '.wma', '.m3u', '.m3u8'
                $lines = foreach ($ext in $types) {
                    "  <Association Identifier=`"$ext`" ProgId=`"VLCRedesign$ext`" ApplicationName=`"VLC Redesign`" />"
                }
                $xml = "<?xml version=`"1.0`" encoding=`"UTF-8`"?>`r`n<DefaultAssociations>`r`n" +
                    ($lines -join "`r`n") + "`r`n</DefaultAssociations>`r`n"
                $file = "$home_dir\default-apps.xml"
                Set-Content -Path $file -Value $xml -Encoding UTF8
                $path = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System'
                if (-not (Test-Path $path)) { New-Item -Path $path -Force | Out-Null }
                New-ItemProperty -Path $path -Name 'DefaultAssociationsConfiguration' -Value $file `
                    -PropertyType String -Force | Out-Null
            }
        } catch {
            Say "PETRI-NOTE VLC Redesign was not installed: $($_.Exception.Message)"
        }
    }

    Say "PETRI-STEP trim $Trim"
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
        'Microsoft.WindowsTerminal', 'Microsoft.DesktopAppInstaller', 'Microsoft.StorePurchaseApp',
        'Microsoft.SecHealthUI', 'Microsoft.VCLibs', 'Microsoft.UI.Xaml', 'Microsoft.NET.Native',
        'Microsoft.WindowsAppRuntime'
    if ($Trim -ne 'super') { $keep += 'Microsoft.Paint', 'Microsoft.Windows.Photos' }
    $removed = @()
    foreach ($package in Get-AppxProvisionedPackage -Online) {
        $wanted = $keep | Where-Object { $package.DisplayName -like "$_*" }
        if (-not $wanted) {
            Remove-AppxProvisionedPackage -Online -PackageName $package.PackageName -ErrorAction SilentlyContinue | Out-Null
            $removed += $package.DisplayName
        }
    }
    # The user signed in now already has its own copy of each app.
    foreach ($package in Get-AppxPackage -AllUsers | Where-Object { $removed -contains $_.Name }) {
        Remove-AppxPackage -Package $package.PackageFullName -AllUsers -ErrorAction SilentlyContinue
    }

    if ($Trim -eq 'super') {
        Set-Policy 'Windows\WindowsCopilot' 'TurnOffWindowsCopilot' 1
        Set-Policy 'Windows\WindowsAI' 'DisableAIDataAnalysis' 1
        Set-Policy 'Windows\GameDVR' 'AllowGameDVR' 0
        Set-Policy 'Windows\AdvertisingInfo' 'DisabledByGroupPolicy' 1
        Set-Policy 'Windows\System' 'EnableActivityFeed' 0
        Set-Policy 'Windows\System' 'PublishUserActivities' 0
        Set-Policy 'Windows\System' 'UploadUserActivities' 0
        Set-Policy 'Windows\Windows Error Reporting' 'Disabled' 1
        Set-Policy 'Windows\LocationAndSensors' 'DisableLocation' 1
        Set-Policy 'Windows\Windows Chat' 'ChatIcon' 3
        Set-Policy 'Windows\CloudContent' 'DisableCloudOptimizedContent' 1
        Set-Policy 'Edge' 'HideFirstRunExperience' 1
        Set-Policy 'Edge' 'StartupBoostEnabled' 0
        Set-Policy 'Edge' 'BackgroundModeEnabled' 0
        Set-Policy 'Windows\AppPrivacy' 'LetAppsRunInBackground' 2
        # A quick desktop over the sandbox screen: no animations or
        # transparency, no wait before startup apps, full power.
        $user = 'HKCU:\Software\Microsoft\Windows\CurrentVersion'
        foreach ($key in "$user\Explorer\VisualEffects", "$user\Themes\Personalize",
            "$user\Explorer\Advanced", "$user\Explorer\Serialize",
            'HKCU:\Control Panel\Desktop\WindowMetrics') {
            if (-not (Test-Path $key)) { New-Item $key -Force | Out-Null }
        }
        Set-ItemProperty "$user\Explorer\VisualEffects" VisualFXSetting 2 -Type DWord
        Set-ItemProperty "$user\Themes\Personalize" EnableTransparency 0 -Type DWord
        Set-ItemProperty "$user\Explorer\Advanced" TaskbarAnimations 0 -Type DWord
        Set-ItemProperty "$user\Explorer\Serialize" StartupDelayInMSec 0 -Type DWord
        Set-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics' MinAnimate '0'
        Set-ItemProperty 'HKCU:\Control Panel\Desktop' MenuShowDelay '0'
        Set-ItemProperty 'HKCU:\Control Panel\Desktop' UserPreferencesMask `
            ([byte[]](0x90, 0x12, 0x03, 0x80, 0x10, 0x00, 0x00, 0x00)) -Type Binary
        & powercfg.exe /setactive SCHEME_MIN | Out-Null
        # Services that only collect data, push messages or serve hardware a
        # sandbox does not have. A service missing on this build is skipped.
        foreach ($service in 'DiagTrack', 'dmwappushservice', 'WerSvc', 'MapsBroker', 'lfsvc',
            'RetailDemo', 'wisvc', 'Fax', 'XblAuthManager', 'XblGameSave', 'XboxNetApiSvc',
            'XboxGipSvc', 'SysMain', 'PcaSvc') {
            if (Get-Service $service -ErrorAction SilentlyContinue) {
                Stop-Service $service -Force -ErrorAction SilentlyContinue
                Set-Service $service -StartupType Disabled -ErrorAction SilentlyContinue
            }
        }
        foreach ($folder in '\Microsoft\Windows\Application Experience\',
            '\Microsoft\Windows\Customer Experience Improvement Program\',
            '\Microsoft\Windows\Feedback\Siuf\', '\Microsoft\Windows\Maps\',
            '\Microsoft\Windows\Windows Error Reporting\') {
            Get-ScheduledTask -TaskPath $folder -ErrorAction SilentlyContinue |
                Disable-ScheduledTask -ErrorAction SilentlyContinue | Out-Null
        }
        & powercfg.exe /hibernate off | Out-Null
        # Old copies of updated system files; the image gets smaller. It
        # takes a few minutes and only saves space.
        # It is never stopped part way: that can break Windows servicing.
        Say 'PETRI-STEP cleanup'
        & dism.exe /Online /Cleanup-Image /StartComponentCleanup /ResetBase /Quiet | Out-Null
        if ($LASTEXITCODE -ne 0) { Say "PETRI-NOTE component cleanup ended with $LASTEXITCODE" }
    }

    # Freed blocks go back to the host, so the sealed image is smaller. It
    # only saves space, so a volume that refuses it does not stop the build.
    try {
        Optimize-Volume -DriveLetter C -ReTrim -ErrorAction Stop | Out-Null
    } catch {
        Say "PETRI-NOTE retrim skipped: $($_.Exception.Message)"
    }

    # The memory in use once the desktop has sat idle for a while, for the
    # image's notes.
    Start-Sleep -Seconds 45
    $os = Get-CimInstance Win32_OperatingSystem
    Say "PETRI-IDLE used_kb=$($os.TotalVisibleMemorySize - $os.FreePhysicalMemory)"
    Say 'PETRI-BUILD-OK'
} catch {
    Say "PETRI-BUILD-FAIL $($_.Exception.Message)"
}
& shutdown.exe /s /t 5 /f
